//! Stable-stop color ramps with straight linear RGBA storage.

use fret_render::{Color, linear_srgb_to_oklab, oklab_to_linear_srgb};

use super::{CanvasGesture, EditTransaction, SnapshotEdit};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GradientStopId(u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GradientInterpolation {
    #[default]
    LinearRgb,
    Oklab,
    Step,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientStop {
    pub id: GradientStopId,
    pub offset: f32,
    pub color: Color,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GradientSnapshot {
    stops: Vec<GradientStop>,
    interpolation: GradientInterpolation,
}

pub type GradientTransaction = EditTransaction<GradientSnapshot>;

#[derive(Debug)]
pub struct GradientRamp {
    edit: SnapshotEdit<GradientSnapshot>,
    next_id: u64,
}

impl GradientRamp {
    pub fn new(start: Color, end: Color) -> Option<Self> {
        Some(Self {
            edit: SnapshotEdit::new(GradientSnapshot {
                stops: vec![
                    GradientStop {
                        id: GradientStopId(0),
                        offset: 0.0,
                        color: valid_color(start)?,
                    },
                    GradientStop {
                        id: GradientStopId(1),
                        offset: 1.0,
                        color: valid_color(end)?,
                    },
                ],
                interpolation: GradientInterpolation::default(),
            }),
            next_id: 2,
        })
    }

    /// Sorted by offset, then by ID at coincident stops.
    pub fn stops(&self) -> &[GradientStop] {
        &self.edit.current.stops
    }

    pub fn interpolation(&self) -> GradientInterpolation {
        self.edit.current.interpolation
    }

    pub fn set_interpolation(&mut self, interpolation: GradientInterpolation) {
        self.edit.current_mut().interpolation = interpolation;
    }

    pub fn add_stop(&mut self, offset: f32) -> Option<GradientStopId> {
        if !offset.is_finite() {
            return None;
        }
        let offset = offset.clamp(0.0, 1.0);
        let color = self.sample(offset);
        let id = GradientStopId(self.next_id);
        self.next_id = self.next_id.checked_add(1)?;
        let index = self.stops().partition_point(|stop| stop.offset <= offset);
        self.edit
            .current_mut()
            .stops
            .insert(index, GradientStop { id, offset, color });
        Some(id)
    }

    pub fn delete_stop(&mut self, id: GradientStopId) -> bool {
        if self.stops().len() <= 2 {
            return false;
        }
        let Some(index) = self.index(id) else {
            return false;
        };
        self.edit.current_mut().stops.remove(index);
        true
    }

    pub fn set_offset(&mut self, id: GradientStopId, offset: f32) -> bool {
        let Some(index) = self.index(id).filter(|_| offset.is_finite()) else {
            return false;
        };
        let stops = &mut self.edit.current_mut().stops;
        let mut stop = stops.remove(index);
        stop.offset = offset.clamp(0.0, 1.0);
        let insertion =
            stops.partition_point(|other| (other.offset, other.id) < (stop.offset, stop.id));
        stops.insert(insertion, stop);
        true
    }

    /// Sets a drag position quantized to a caller-selected step aligned to zero.
    pub fn set_offset_snapped(&mut self, id: GradientStopId, offset: f32, step: f32) -> bool {
        if !offset.is_finite() || !step.is_finite() || step <= 0.0 || step > 1.0 {
            return false;
        }
        let offset = offset.clamp(0.0, 1.0);
        let step = f64::from(step);
        let snapped = if offset == 1.0 {
            offset
        } else {
            ((f64::from(offset) / step).round() * step) as f32
        };
        self.set_offset(id, snapped)
    }

    pub fn set_color(&mut self, id: GradientStopId, color: Color) -> bool {
        let Some((index, color)) = self.index(id).zip(valid_color(color)) else {
            return false;
        };
        self.edit.current_mut().stops[index].color = color;
        true
    }

    /// At an exact offset, the last coincident stop wins. Between stops, colors and alpha
    /// interpolate in premultiplied space for both smooth modes, then return to straight RGBA.
    pub fn sample(&self, t: f32) -> Color {
        let stops = self.stops();
        let t = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
        let right = stops.partition_point(|stop| stop.offset <= t);
        if right == 0 {
            return stops[0].color;
        }
        let left = stops[right - 1];
        let Some(right) = stops.get(right) else {
            return left.color;
        };
        let mode = self.interpolation();
        if left.offset == t || mode == GradientInterpolation::Step {
            return left.color;
        }
        let amount = (f64::from(t) - f64::from(left.offset))
            / (f64::from(right.offset) - f64::from(left.offset));
        interpolate(left.color, right.color, amount, mode)
    }

    pub fn snapshot(&self) -> GradientSnapshot {
        self.edit.current.clone()
    }

    /// Replays a snapshot from this editor and retires any in-flight gesture.
    pub fn restore(&mut self, snapshot: &GradientSnapshot) {
        self.next_id = snapshot
            .stops
            .iter()
            .fold(self.next_id, |next, stop| next.max(stop.id.0 + 1));
        self.edit.restore(snapshot);
    }

    pub fn begin_gesture(&mut self) -> bool {
        self.edit.begin()
    }

    /// The current instance and gesture identity, if an edit is open.
    pub fn active_gesture(&self) -> Option<CanvasGesture> {
        self.edit.active_gesture()
    }

    /// Whether the draft differs from the Begin snapshot, without cloning either.
    pub fn gesture_changed(&self) -> bool {
        self.edit.gesture_changed()
    }

    /// The immutable Begin snapshot of the active gesture.
    pub fn session_baseline(&self) -> Option<&GradientSnapshot> {
        self.edit.baseline()
    }

    /// Clones a changed proposal while keeping the baseline and draft available.
    pub fn pending_transaction(&self) -> Option<GradientTransaction> {
        self.edit.pending_transaction()
    }

    /// Retires the active gesture after the caller accepts its current draft.
    /// Returns `true` if a gesture ended, including an unchanged gesture.
    pub fn finalize_gesture(&mut self) -> bool {
        self.edit.finish().is_some()
    }

    /// Commits locally and transfers one changed transaction to the caller.
    pub fn commit_gesture(&mut self) -> Option<GradientTransaction> {
        self.edit.commit()
    }

    /// Restores the Begin snapshot and retires the gesture after rejection.
    pub fn rollback_gesture(&mut self) -> bool {
        self.edit.rollback()
    }

    /// Use on Escape or pointer-capture loss.
    pub fn cancel_gesture(&mut self) -> bool {
        self.rollback_gesture()
    }

    /// Applies the result to a matching baseline. An already-applied result also succeeds.
    /// Returns `false` on an active gesture or a snapshot conflict.
    pub fn replay_transaction(&mut self, edit: &GradientTransaction) -> bool {
        if !self.edit.can_replay(edit) {
            return false;
        }
        self.restore(&edit.after);
        true
    }

    fn index(&self, id: GradientStopId) -> Option<usize> {
        self.stops().iter().position(|stop| stop.id == id)
    }
}

fn valid_color(color: Color) -> Option<Color> {
    color
        .to_array()
        .into_iter()
        .all(f32::is_finite)
        .then(|| Color {
            a: color.a.clamp(0.0, 1.0),
            ..color
        })
}

fn interpolate(left: Color, right: Color, amount: f64, mode: GradientInterpolation) -> Color {
    let left_weight = f64::from(left.a) * (1.0 - amount);
    let right_weight = f64::from(right.a) * amount;
    let alpha = (left_weight + right_weight) as f32;
    if alpha == 0.0 {
        return Color::TRANSPARENT;
    }
    if left_weight == 0.0 {
        return Color { a: alpha, ..right };
    }
    if right_weight == 0.0 || left == right {
        return Color { a: alpha, ..left };
    }
    let coordinates = |color: Color| {
        let rgb = [color.r, color.g, color.b].map(f64::from);
        if mode == GradientInterpolation::Oklab {
            linear_srgb_to_oklab(rgb)
        } else {
            rgb
        }
    };
    let left = coordinates(left);
    let right = coordinates(right);
    let weight = right_weight / (left_weight + right_weight);
    let mixed =
        std::array::from_fn(|channel| left[channel] * (1.0 - weight) + right[channel] * weight);
    let rgb = if mode == GradientInterpolation::Oklab {
        oklab_to_linear_srgb(mixed)
    } else {
        mixed
    };
    let [red, green, blue] =
        rgb.map(|channel| channel.clamp(f64::from(f32::MIN), f64::from(f32::MAX)) as f32);
    Color::from_linear(red, green, blue, alpha)
}
