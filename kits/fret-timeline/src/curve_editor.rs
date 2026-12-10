//! Shared time projection, an independent value axis, and direct Canvas curve geometry.

use fret_canvas::{
    CurveKey, CurveKeyId, GridAxis, SelectionMatch, SelectionRect, TangentMode, TangentSide,
    ViewGrid, ViewPanner,
};
use fret_render::Rect;
use smallvec::SmallVec;

use crate::{
    TimeAxisTransform, TimeRange, TimelineController, TimelineSelectId, TimelineTrack, TrackId,
    dopesheet::{bottom, contains, right},
    model::NumericTrack,
    time_axis::snap_interval,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurveTangentMode {
    Auto,
    Aligned,
    Broken,
    Linear,
    /// Keeps the outgoing segment at this key's value until the next key.
    Constant,
}

impl CurveTangentMode {
    pub(crate) fn canvas_mode(self) -> Option<TangentMode> {
        match self {
            Self::Auto => Some(TangentMode::Auto),
            Self::Aligned => Some(TangentMode::Linked),
            Self::Broken => Some(TangentMode::Broken),
            Self::Linear => Some(TangentMode::Linear),
            Self::Constant => None,
        }
    }
}

impl From<TangentMode> for CurveTangentMode {
    fn from(mode: TangentMode) -> Self {
        match mode {
            TangentMode::Auto => Self::Auto,
            TangentMode::Linked => Self::Aligned,
            TangentMode::Broken => Self::Broken,
            TangentMode::Linear => Self::Linear,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CurveSegment {
    Bezier([[f64; 2]; 4]),
    Constant { start: [f64; 2], end: [f64; 2] },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TangentHandle {
    pub track: TrackId,
    pub key: CurveKeyId,
    pub side: TangentSide,
    pub point: [f64; 2],
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub enum ValueSnapMode {
    #[default]
    None,
    Step(f64),
}

impl ValueSnapMode {
    /// A positive, finite step snaps values to a grid anchored at zero.
    pub fn snap(self, value: f64) -> f64 {
        match self {
            Self::None => value,
            Self::Step(step) => snap_interval(value, step),
        }
    }
}

/// Value increases upward. The pane's vertical center is independent of the time transform.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ValueAxisTransform {
    center: f64,
    pixels_per_value: f64,
}

impl Default for ValueAxisTransform {
    fn default() -> Self {
        Self {
            center: 0.0,
            pixels_per_value: 32.0,
        }
    }
}

impl ValueAxisTransform {
    pub fn value_to_screen(self, pane: Rect, value: f64) -> f64 {
        center_y(pane) - (value - self.center) * self.pixels_per_value
    }

    pub fn screen_to_value(self, pane: Rect, y: f64) -> f64 {
        self.center + (center_y(pane) - y) / self.pixels_per_value
    }

    pub fn pan_by(&mut self, pixels: f64) -> bool {
        let center = self.center + pixels / self.pixels_per_value;
        if !center.is_finite() {
            return false;
        }
        self.set_center(center);
        true
    }

    pub fn zoom_at(&mut self, pane: Rect, y: f64, factor: f64) -> bool {
        let Some(mut panner) = self.panner(pane) else {
            return false;
        };
        if !panner.zoom_at([0.5, y], factor) {
            return false;
        }
        *self = Self {
            center: -panner.center()[1],
            pixels_per_value: panner.zoom(),
        };
        true
    }

    /// Fits the value range, keeping the current transform if either endpoint stays outside
    /// the pane after clamping the center and zoom.
    pub fn fit_values(&mut self, pane: Rect, min: f64, max: f64, padding: f64) -> bool {
        let span = max - min;
        let height = f64::from(pane.height);
        let available = height - 2.0 * padding;
        if !span.is_finite()
            || span < 0.0
            || !available.is_finite()
            || available <= 0.0
            || padding < 0.0
        {
            return false;
        }
        let visible_y = f64::from(pane.y)..bottom(pane);
        let mut fitted = *self;
        if span > 0.0 {
            // Leave room for key centers to round to f32 inside the half-open clip.
            let rounding = visible_y.start.abs().max(visible_y.end.abs()) * f64::from(f32::EPSILON);
            let available = available.min(height - 2.0 * rounding);
            fitted.pixels_per_value = (available / span).clamp(1e-6, 1e9);
        }
        fitted.set_center(min.midpoint(max));
        let visible = [min, max].into_iter().all(|value| {
            let y = fitted.value_to_screen(pane, value) as f32;
            visible_y.contains(&f64::from(y))
        });
        if visible {
            *self = fitted;
        }
        visible
    }

    pub fn grid(self, pane: Rect) -> Option<ViewGrid> {
        let mut grid = self.panner(pane)?.grid();
        grid.ticks.retain(|tick| tick.axis == GridAxis::Y);
        for tick in &mut grid.ticks {
            tick.data = -tick.data + 0.0;
            if let Some(positive) = tick.label.strip_prefix('-') {
                tick.label = positive.to_owned();
            } else if tick.data < 0.0 && tick.major {
                tick.label.insert(0, '-');
            }
        }
        Some(grid)
    }

    pub(crate) fn panner(self, pane: Rect) -> Option<ViewPanner> {
        let mut panner = ViewPanner::new(Rect::new(0.0, pane.y, 1.0, pane.height), 1e-6, 1e9)?;
        panner
            .set_view([0.0, -self.center], self.pixels_per_value)
            .then_some(panner)
    }

    fn set_center(&mut self, center: f64) {
        let limit = 281_474_976_710_656.0 / self.pixels_per_value;
        self.center = center.clamp(-limit, limit);
    }
}

fn center_y(pane: Rect) -> f64 {
    f64::from(pane.y).midpoint(bottom(pane))
}

#[derive(Debug)]
pub struct CurveEditor<'a> {
    timeline: &'a TimelineController,
    bounds: Rect,
    tracks: SmallVec<[usize; 8]>,
}

impl<'a> CurveEditor<'a> {
    pub(crate) fn new(timeline: &'a TimelineController, bounds: Rect, row_height: f64) -> Self {
        let snapshot = timeline.snapshot();
        let window = snapshot.row_range(timeline.scroll_offset(), row_height);
        let selected = timeline
            .selection()
            .iter()
            .filter_map(|id| snapshot.index(id.track()));
        let mut tracks: SmallVec<_> = snapshot.rows[window]
            .iter()
            .copied()
            .chain(selected)
            .filter(|&index| {
                snapshot.is_expanded(index) && snapshot.tracks[index].curve().is_some()
            })
            .collect();
        tracks.sort_unstable();
        tracks.dedup();
        Self {
            timeline,
            bounds,
            tracks,
        }
    }

    pub fn time_axis(&self) -> &'a TimeAxisTransform {
        self.timeline.time_axis()
    }

    pub fn value_axis(&self) -> &'a ValueAxisTransform {
        self.timeline.value_axis()
    }

    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    pub fn tracks(&self) -> impl ExactSizeIterator<Item = &'a TimelineTrack> + '_ {
        self.tracks
            .iter()
            .map(|&index| &self.timeline.snapshot.tracks[index])
    }

    pub fn value_extent(&self) -> Option<[f64; 2]> {
        let [mut min, mut max] = [f64::INFINITY, f64::NEG_INFINITY];
        for track in self.tracks() {
            for key in visible_keys(track, self.visible_time()?) {
                let value = key.position_f64()[1];
                min = min.min(value);
                max = max.max(value);
            }
        }
        (min <= max).then_some([min, max])
    }

    pub fn data_to_screen(&self, [time, value]: [f64; 2]) -> [f64; 2] {
        [
            self.time_axis().time_to_screen(time),
            self.value_axis().value_to_screen(self.bounds, value),
        ]
    }

    pub(crate) fn visible_key_center(&self, key: &CurveKey) -> Option<[f32; 2]> {
        let center = self
            .data_to_screen(key.position_f64())
            .map(|coord| coord as f32);
        contains(self.bounds, center).then_some(center)
    }

    pub fn screen_to_data(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        [
            self.time_axis().screen_to_time(x),
            self.value_axis().screen_to_value(self.bounds, y),
        ]
    }

    pub fn keys(&self, track: TrackId) -> &'a [CurveKey] {
        self.timeline
            .snapshot
            .track(track)
            .zip(self.visible_time())
            .map_or(&[], |(track, time)| visible_keys(track, time))
    }

    pub fn segment(&self, track: TrackId, left: CurveKeyId) -> Option<CurveSegment> {
        let track = self.timeline.snapshot.track(track)?.numeric_track()?;
        segment_at(track, track.curve.key_index(left)?)
    }

    pub fn segments(&self, track: TrackId) -> impl Iterator<Item = CurveSegment> + 'a {
        let range = self.visible_time();
        self.timeline
            .snapshot
            .track(track)
            .and_then(TimelineTrack::numeric_track)
            .zip(range)
            .into_iter()
            .flat_map(|(track, range)| {
                let keys = track.curve.keys();
                let start = keys
                    .partition_point(|key| key.x() < range.start())
                    .saturating_sub(1);
                let end = keys
                    .partition_point(|key| key.x() <= range.end())
                    .min(keys.len().saturating_sub(1));
                (start..end).filter_map(|index| segment_at(track, index))
            })
    }

    pub fn tangent_mode(&self, track: TrackId, key: CurveKeyId) -> Option<CurveTangentMode> {
        let track = self.timeline.snapshot.track(track)?;
        let index = track.key_index(key.into())?;
        let curve = track.numeric_track()?;
        Some(if curve.held.contains(&key) {
            CurveTangentMode::Constant
        } else {
            curve.curve.keys()[index].mode.into()
        })
    }

    pub fn tangent_handle(
        &self,
        track: TrackId,
        key: CurveKeyId,
        side: TangentSide,
    ) -> Option<TangentHandle> {
        let model = self.timeline.snapshot.track(track)?;
        let index = model.key_index(key.into())?;
        let curve = model.numeric_track()?;
        let (left, point) = match side {
            TangentSide::In => (index.checked_sub(1)?, 2),
            TangentSide::Out => (index, 1),
        };
        let CurveSegment::Bezier(points) = segment_at(curve, left)? else {
            return None;
        };
        Some(TangentHandle {
            track,
            key,
            side,
            point: points[point],
        })
    }

    pub fn hit_key(&self, point: [f32; 2], radius: f32) -> Option<TimelineSelectId> {
        if !contains(self.bounds, point) || !radius.is_finite() || radius < 0.0 {
            return None;
        }
        let radius = f64::from(radius);
        let [x, y] = point.map(f64::from);
        let left = (x - radius).max(f64::from(self.bounds.x));
        let right = (x + radius).min(right(self.bounds));
        let time = self.time_axis().visible_time(left..right)?;
        self.tracks()
            .flat_map(|track| {
                visible_keys(track, time).iter().filter_map(move |key| {
                    let [kx, ky] = self.visible_key_center(key)?.map(f64::from);
                    Some((
                        (kx - x).hypot(ky - y),
                        TimelineSelectId::Key(track.id, key.id.into()),
                    ))
                })
            })
            .filter(|(distance, _)| *distance <= radius)
            .min_by(|(left, _), (right, _)| left.total_cmp(right))
            .map(|(_, id)| id)
    }

    /// Selects visible key centers using both the time and value bounds of the box.
    pub fn marquee(&self, bounds: Rect) -> Option<Vec<TimelineSelectId>> {
        SelectionRect::new(bounds, SelectionMatch::Contains)?;
        let left = f64::from(bounds.x.max(self.bounds.x));
        let right = right(bounds).min(right(self.bounds).next_down());
        let top = f64::from(bounds.y.max(self.bounds.y));
        let bottom = bottom(bounds).min(bottom(self.bounds).next_down());
        let Some(time) = self.time_axis().visible_time(left..right) else {
            return Some(Vec::new());
        };
        let value = self.value_axis().screen_to_value(self.bounds, bottom)
            ..=self.value_axis().screen_to_value(self.bounds, top);
        Some(
            self.tracks()
                .flat_map(|track| {
                    let value = &value;
                    visible_keys(track, time).iter().filter_map(move |key| {
                        value
                            .contains(&f64::from(key.position[1]))
                            .then_some(TimelineSelectId::Key(track.id, key.id.into()))
                    })
                })
                .collect(),
        )
    }

    /// Tangent picking uses the same effective control points as the drawn Bézier segments.
    pub fn hit_tangent(&self, point: [f32; 2], radius: f32) -> Option<TangentHandle> {
        if !contains(self.bounds, point) || !radius.is_finite() || radius < 0.0 {
            return None;
        }
        let [x, y] = point.map(f64::from);
        self.tangents()
            .filter_map(|handle| {
                let [hx, hy] = self.data_to_screen(handle.point);
                let clipped_x = hx.clamp(f64::from(self.bounds.x), right(self.bounds));
                let clipped_y = hy.clamp(f64::from(self.bounds.y), bottom(self.bounds));
                ((hx - clipped_x).hypot(hy - clipped_y) < f64::from(TANGENT_HANDLE_RADIUS))
                    .then_some(((x - hx).hypot(y - hy), handle))
            })
            .filter(|(distance, _)| *distance <= f64::from(radius))
            .min_by(|(left, _), (right, _)| left.total_cmp(right))
            .map(|(_, handle)| handle)
    }

    pub fn tangents(&self) -> impl Iterator<Item = TangentHandle> + '_ {
        self.tracks()
            .filter(|track| !track.locked)
            .flat_map(move |track| {
                self.keys(track.id)
                    .iter()
                    .filter(move |key| {
                        self.timeline
                            .selection()
                            .contains(&TimelineSelectId::Key(track.id, key.id.into()))
                    })
                    .flat_map(move |key| {
                        [TangentSide::In, TangentSide::Out]
                            .into_iter()
                            .filter_map(move |side| self.tangent_handle(track.id, key.id, side))
                    })
            })
    }

    fn visible_time(&self) -> Option<TimeRange> {
        self.time_axis()
            .visible_time(f64::from(self.bounds.x)..right(self.bounds))
    }
}

pub(crate) const TANGENT_HANDLE_RADIUS: f32 = 2.6;

impl TimelineTrack {
    /// Samples the numeric track, including its outgoing Constant segments.
    pub fn sample_curve(&self, time_secs: f32) -> Option<f32> {
        self.sample_curve_f64(f64::from(time_secs))
    }

    pub fn sample_curve_f64(&self, time_secs: f64) -> Option<f32> {
        let numeric = self.numeric_track()?;
        let keys = numeric.curve.keys();
        let next = keys.partition_point(|key| key.x() < time_secs);
        if let Some((left, right)) = next
            .checked_sub(1)
            .and_then(|index| keys.get(index))
            .zip(keys.get(next))
            && time_secs < right.x()
            && numeric.held.contains(&left.id)
        {
            return Some(left.position[1]);
        }
        Some(numeric.curve.sample_f64(time_secs))
    }
}

fn visible_keys(track: &TimelineTrack, time: TimeRange) -> &[CurveKey] {
    let keys = track.curve().map_or(&[][..], |curve| curve.keys());
    let start = keys.partition_point(|key| key.x() < time.start());
    let end = keys.partition_point(|key| key.x() <= time.end());
    &keys[start..end]
}

fn segment_at(track: &NumericTrack, index: usize) -> Option<CurveSegment> {
    let points = track.curve.segment_at(index)?;
    Some(if track.held.contains(&track.curve.keys()[index].id) {
        CurveSegment::Constant {
            start: points[0],
            end: points[3],
        }
    } else {
        CurveSegment::Bezier(points)
    })
}
