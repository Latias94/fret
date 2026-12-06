//! Stable-key 1D curves with strictly ordered abscissas and monotone Bezier time.

use std::ops::RangeInclusive;

use super::{CanvasGesture, EditTransaction, SnapshotEdit};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CurveKeyId(u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TangentMode {
    Linked,
    Broken,
    Auto,
    Linear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TangentSide {
    In,
    Out,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CurveKey {
    pub id: CurveKeyId,
    pub position: [f32; 2],
    pub mode: TangentMode,
    /// Authored offset from the key. Get the effective handles with `segment`.
    pub in_tangent: [f64; 2],
    pub out_tangent: [f64; 2],
}

#[derive(Debug, Clone, PartialEq)]
pub struct CurveSnapshot {
    domain: RangeInclusive<f32>,
    values: RangeInclusive<f32>,
    keys: Vec<CurveKey>,
}

pub type CurveTransaction = EditTransaction<CurveSnapshot>;

#[derive(Debug)]
pub struct BezierCurve {
    edit: SnapshotEdit<CurveSnapshot>,
    next_id: u64,
}

impl BezierCurve {
    pub fn new(domain: RangeInclusive<f32>, values: RangeInclusive<f32>) -> Option<Self> {
        let valid = [&domain, &values]
            .into_iter()
            .all(|range| range.start().is_finite() && range.end().is_finite() && !range.is_empty());
        valid.then_some(Self {
            edit: SnapshotEdit::new(CurveSnapshot {
                domain,
                values,
                keys: Vec::new(),
            }),
            next_id: 0,
        })
    }

    pub fn keys(&self) -> &[CurveKey] {
        &self.edit.current.keys
    }

    pub fn add_key(&mut self, position: [f32; 2]) -> Option<CurveKeyId> {
        let position = self.clamp_position(position)?;
        let index = self
            .keys()
            .partition_point(|key| key.position[0] < position[0]);
        if self
            .keys()
            .get(index)
            .is_some_and(|key| key.position[0] == position[0])
        {
            return None;
        }
        let id = CurveKeyId(self.next_id);
        self.next_id = self.next_id.checked_add(1)?;
        self.edit.current_mut().keys.insert(
            index,
            CurveKey {
                id,
                position,
                mode: TangentMode::Auto,
                in_tangent: [0.0; 2],
                out_tangent: [0.0; 2],
            },
        );
        Some(id)
    }

    pub fn delete_key(&mut self, id: CurveKeyId) -> bool {
        let Some(index) = self.index(id) else {
            return false;
        };
        self.edit.current_mut().keys.remove(index);
        true
    }

    /// Dragging and numeric edits share the same range and strict neighbor constraints.
    pub fn set_key_position(&mut self, id: CurveKeyId, position: [f32; 2]) -> bool {
        let Some((index, mut position)) = self.index(id).zip(self.clamp_position(position)) else {
            return false;
        };
        let min = index
            .checked_sub(1)
            .map_or(*self.edit.current.domain.start(), |previous| {
                self.keys()[previous].position[0].next_up()
            });
        let max = self
            .keys()
            .get(index + 1)
            .map_or(*self.edit.current.domain.end(), |next| {
                next.position[0].next_down()
            });
        position[0] = position[0].clamp(min, max);
        self.edit.current_mut().keys[index].position = position;
        true
    }

    pub fn drag_key(&mut self, id: CurveKeyId, position: [f32; 2]) -> bool {
        self.set_key_position(id, position)
    }

    pub fn set_tangent_mode(&mut self, id: CurveKeyId, mode: TangentMode) -> bool {
        let Some(index) = self.index(id) else {
            return false;
        };
        let mut key = self.keys()[index];
        if key.mode == mode {
            return true;
        }
        if matches!(mode, TangentMode::Linked | TangentMode::Broken) {
            if matches!(key.mode, TangentMode::Auto | TangentMode::Linear) {
                key.in_tangent = index
                    .checked_sub(1)
                    .map_or([0.0; 2], |previous| self.handle(index, previous));
                key.out_tangent = self
                    .keys()
                    .get(index + 1)
                    .map_or([0.0; 2], |_| self.handle(index, index + 1));
            }
            if mode == TangentMode::Linked {
                if key.out_tangent == [0.0; 2] {
                    key.out_tangent = mirrored(key.in_tangent, key.out_tangent);
                } else {
                    key.in_tangent = mirrored(key.out_tangent, key.in_tangent);
                }
            }
        }
        key.mode = mode;
        self.edit.current_mut().keys[index] = key;
        true
    }

    /// Edits the authored offset of a manual handle. Linking preserves the opposite handle's
    /// length when possible. Auto and Linear handles are derived from adjacent keys.
    pub fn drag_tangent(
        &mut self,
        id: CurveKeyId,
        side: TangentSide,
        mut offset: [f64; 2],
    ) -> bool {
        let Some(index) = self.index(id) else {
            return false;
        };
        if !offset.into_iter().all(f64::is_finite)
            || !matches!(
                self.keys()[index].mode,
                TangentMode::Linked | TangentMode::Broken
            )
        {
            return false;
        }
        let key = &mut self.edit.current_mut().keys[index];
        let limit = 2.0 * f64::from(f32::MAX);
        offset = offset.map(|coord| coord.clamp(-limit, limit));
        let (handle, opposite) = match side {
            TangentSide::In => {
                offset[0] = offset[0].min(0.0);
                (&mut key.in_tangent, &mut key.out_tangent)
            }
            TangentSide::Out => {
                offset[0] = offset[0].max(0.0);
                (&mut key.out_tangent, &mut key.in_tangent)
            }
        };
        *handle = offset;
        if key.mode == TangentMode::Linked {
            *opposite = mirrored(offset, *opposite);
        }
        true
    }

    /// Effective control points of the segment starting at the supplied key.
    pub fn segment(&self, left: CurveKeyId) -> Option<[[f64; 2]; 4]> {
        let index = self.index(left)?;
        self.keys().get(index + 1)?;
        Some(self.segment_at(index))
    }

    pub fn sample(&self, x: f32) -> f32 {
        let Some(first) = self.keys().first() else {
            return self.clamp_value(0.0);
        };
        if x.is_nan() || x <= first.position[0] {
            return first.position[1];
        }
        let right = self.keys().partition_point(|key| key.position[0] < x);
        let Some(key) = self.keys().get(right) else {
            return self.keys()[right - 1].position[1];
        };
        if key.position[0] == x {
            return key.position[1];
        }
        let mut segment = self.segment_at(right - 1);
        let x = f64::from(x);
        if x > segment[0][0].midpoint(segment[3][0]) {
            segment.reverse();
        }
        let start = segment[0][0];
        let span = segment[3][0] - start;
        let controls = segment.map(|point| (point[0] - start) / span);
        let target = (x - start) / span;
        let parameter = solve_time(controls, target);
        self.clamp_value(cubic(segment.map(|point| point[1]), parameter) as f32)
    }

    pub fn snapshot(&self) -> CurveSnapshot {
        self.edit.current.clone()
    }

    /// Replays a snapshot from this editor and retires any in-flight gesture.
    pub fn restore(&mut self, snapshot: &CurveSnapshot) {
        self.next_id = snapshot
            .keys
            .iter()
            .fold(self.next_id, |next, key| next.max(key.id.0 + 1));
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
    pub fn session_baseline(&self) -> Option<&CurveSnapshot> {
        self.edit.baseline()
    }

    /// Clones a changed proposal while keeping the baseline and draft available.
    pub fn pending_transaction(&self) -> Option<CurveTransaction> {
        self.edit.pending_transaction()
    }

    /// Retires the active gesture after the caller accepts its current draft.
    /// Returns `true` if a gesture ended, including an unchanged gesture.
    pub fn finalize_gesture(&mut self) -> bool {
        self.edit.finish().is_some()
    }

    /// Commits locally and transfers one changed transaction to the caller.
    pub fn commit_gesture(&mut self) -> Option<CurveTransaction> {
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
    pub fn replay_transaction(&mut self, edit: &CurveTransaction) -> bool {
        if !self.edit.can_replay(edit) {
            return false;
        }
        self.restore(&edit.after);
        true
    }

    fn index(&self, id: CurveKeyId) -> Option<usize> {
        self.keys().iter().position(|key| key.id == id)
    }

    fn clamp_position(&self, [x, y]: [f32; 2]) -> Option<[f32; 2]> {
        (x.is_finite() && y.is_finite()).then(|| {
            [
                x.clamp(
                    *self.edit.current.domain.start(),
                    *self.edit.current.domain.end(),
                ),
                self.clamp_value(y),
            ]
        })
    }

    fn clamp_value(&self, value: f32) -> f32 {
        value.clamp(
            *self.edit.current.values.start(),
            *self.edit.current.values.end(),
        )
    }

    fn segment_at(&self, left: usize) -> [[f64; 2]; 4] {
        let right = left + 1;
        let start = self.keys()[left].position.map(f64::from);
        let end = self.keys()[right].position.map(f64::from);
        let out = self.handle(left, right);
        let incoming = self.handle(right, left);
        let span = end[0] - start[0];
        let reach = out[0] - incoming[0];
        let scale = if reach > span { span / reach } else { 1.0 };
        let mut first = std::array::from_fn(|axis| start[axis] + out[axis] * scale);
        let mut second = std::array::from_fn(|axis| end[axis] + incoming[axis] * scale);
        first[0] = first[0].clamp(start[0], end[0]);
        second[0] = second[0].clamp(first[0], end[0]);
        [start, first, second, end]
    }

    fn handle(&self, index: usize, neighbor: usize) -> [f64; 2] {
        let key = self.keys()[index];
        let other = self.keys()[neighbor];
        let dx = (f64::from(other.position[0]) - f64::from(key.position[0])) / 3.0;
        match key.mode {
            TangentMode::Auto => [dx, dx * self.auto_slope(index)],
            TangentMode::Linear => [
                dx,
                (f64::from(other.position[1]) - f64::from(key.position[1])) / 3.0,
            ],
            TangentMode::Linked | TangentMode::Broken if neighbor < index => key.in_tangent,
            TangentMode::Linked | TangentMode::Broken => key.out_tangent,
        }
    }

    fn auto_slope(&self, index: usize) -> f64 {
        let current = self.keys()[index].position.map(f64::from);
        let slope = |neighbor: &CurveKey| {
            let other = neighbor.position.map(f64::from);
            let width = (other[0] - current[0]).abs();
            (width, (other[1] - current[1]) / (other[0] - current[0]))
        };
        let left = index
            .checked_sub(1)
            .map(|previous| slope(&self.keys()[previous]));
        let right = self.keys().get(index + 1).map(slope);
        match (left, right) {
            (Some((left_width, left)), Some((right_width, right))) if left * right > 0.0 => {
                let left_weight = 2.0 * right_width + left_width;
                let right_weight = right_width + 2.0 * left_width;
                (left_weight + right_weight) / (left_weight / left + right_weight / right)
            }
            (Some((_, slope)), None) | (None, Some((_, slope))) => slope,
            _ => 0.0,
        }
    }
}

fn mirrored(offset: [f64; 2], opposite: [f64; 2]) -> [f64; 2] {
    let length = offset[0].hypot(offset[1]);
    let opposite_length = opposite[0].hypot(opposite[1]);
    if length == 0.0 {
        return [0.0; 2];
    }
    let length_to_keep = if opposite_length == 0.0 {
        length
    } else {
        opposite_length
    };
    offset.map(|coord| -(coord / length) * length_to_keep)
}

fn solve_time(controls: [f64; 4], target: f64) -> f64 {
    let mut low = 0.0;
    let mut high = 1.0_f64;
    loop {
        let parameter = high.midpoint(low);
        let value = cubic(controls, parameter);
        if value == target || parameter == low || parameter == high {
            return parameter;
        }
        if value < target {
            low = parameter;
        } else {
            high = parameter;
        }
    }
}

fn cubic([start, first, second, end]: [f64; 4], parameter: f64) -> f64 {
    let mix = |from, to| from * (1.0 - parameter) + to * parameter;
    let left = mix(start, first);
    let middle = mix(first, second);
    let right = mix(second, end);
    mix(mix(left, middle), mix(middle, right))
}
