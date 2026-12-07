//! Stable track and key identities, with a prefix index over the expanded track order.

use std::ops::Range;

use fret_base::{ReadingAnchor, ScrollAnchor, SegmentTree, SizeModel, VirtualAxis, VirtualPlan};
use fret_canvas::{BezierCurve, CurveKeyId, CurveSnapshot, TangentMode};
use rustc_hash::{FxHashMap, FxHashSet};
use smol_str::SmolStr;
use thiserror::Error;

use crate::{
    LoopRegion, MarkerId, TimeRange, TimelineKeyValue, TimelineMarker, transport::MarkerIndex,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TrackId(pub u64);

/// A numeric key keeps its original Canvas identity. Event identities are supplied by the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyId {
    Curve(CurveKeyId),
    Event(u64),
}

impl From<CurveKeyId> for KeyId {
    fn from(id: CurveKeyId) -> Self {
        Self::Curve(id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TimelineSelectId {
    Track(TrackId),
    Key(TrackId, KeyId),
}

impl TimelineSelectId {
    pub fn track(self) -> TrackId {
        match self {
            Self::Track(id) | Self::Key(id, _) => id,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EventKey {
    pub id: u64,
    pub time_secs: f64,
    pub label: SmolStr,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Keyframe {
    pub id: KeyId,
    pub time_secs: f64,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TimelineError {
    #[error("duplicate track {0:?}")]
    DuplicateTrack(TrackId),
    #[error("parent {parent:?} must be a group preceding track {track:?}")]
    InvalidParent { track: TrackId, parent: TrackId },
    #[error("track {0:?} needs a positive, finite row height")]
    InvalidHeight(TrackId),
    #[error("track sizes exceed the virtual axis range")]
    AxisOverflow,
    #[error("event key {0} has a non-finite time or a duplicate identity")]
    InvalidEvent(u64),
    #[error("a timeline edit is already active")]
    Busy,
    #[error("the requested edit target is missing, hidden, or locked")]
    Uneditable,
    #[error("the requested position or edit extent is invalid")]
    InvalidPosition,
    #[error("track {0:?} differs from the transaction baseline")]
    Conflict(TrackId),
    #[error("marker {0:?} has a non-finite time or a duplicate identity")]
    InvalidMarker(MarkerId),
    #[error("marker {0:?} differs from the transaction baseline")]
    MarkerConflict(MarkerId),
    #[error("the loop region differs from the transaction baseline")]
    LoopConflict,
}

#[derive(Debug)]
pub struct TimelineTrack {
    pub id: TrackId,
    pub label: SmolStr,
    pub height: f32,
    pub collapsed: bool,
    pub muted: bool,
    pub locked: bool,
    pub parent: Option<TrackId>,
    pub(crate) content: TrackContent,
}

#[derive(Debug)]
pub(crate) enum TrackContent {
    Group,
    Curve(Box<NumericTrack>),
    Events(Box<EventTrack>),
}

#[derive(Debug)]
pub(crate) struct NumericTrack {
    pub(crate) curve: BezierCurve,
    // Each entry holds the segment starting at that key.
    pub(crate) held: FxHashSet<CurveKeyId>,
}

#[derive(Debug, Default)]
pub(crate) struct EventTrack {
    pub(crate) keys: Vec<EventKey>,
    indices: FxHashMap<u64, usize>,
    next_id: u64,
    // Host IDs can be sparse. Keep those ahead of the allocation cursor reserved even if
    // an edit deletes them, while the cursor itself reserves every locally issued ID.
    reserved: FxHashSet<u64>,
}

impl EventTrack {
    pub(crate) fn restore(&mut self, keys: &[EventKey]) {
        self.keys.clear();
        self.keys.extend_from_slice(keys);
        self.reindex();
    }

    fn reindex(&mut self) {
        self.indices.clear();
        for (index, key) in self.keys.iter().enumerate() {
            self.indices.insert(key.id, index);
            if key.id >= self.next_id {
                self.reserved.insert(key.id);
            }
        }
    }

    fn allocate_id(&mut self) -> Option<u64> {
        loop {
            let id = self.next_id;
            self.next_id = id.checked_add(1)?;
            if !self.reserved.remove(&id) {
                return Some(id);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TrackState {
    Curve {
        curve: CurveSnapshot,
        held: FxHashSet<CurveKeyId>,
    },
    Events(Vec<EventKey>),
}

impl TimelineTrack {
    pub fn group(id: TrackId, label: impl Into<SmolStr>) -> Self {
        Self::new(id, label, TrackContent::Group)
    }

    pub fn numeric(id: TrackId, label: impl Into<SmolStr>, mut curve: BezierCurve) -> Self {
        // Adoption starts from the displayed values and retires any Canvas-local gesture.
        curve.finalize_gesture();
        let numeric = NumericTrack {
            curve,
            held: FxHashSet::default(),
        };
        Self::new(id, label, TrackContent::Curve(Box::new(numeric)))
    }

    pub fn events(
        id: TrackId,
        label: impl Into<SmolStr>,
        mut keys: Vec<EventKey>,
    ) -> Result<Self, TimelineError> {
        keys.sort_by(|left, right| left.time_secs.total_cmp(&right.time_secs));
        let mut events = EventTrack {
            keys,
            ..EventTrack::default()
        };
        for (index, key) in events.keys.iter().enumerate() {
            if !key.time_secs.is_finite() || events.indices.insert(key.id, index).is_some() {
                return Err(TimelineError::InvalidEvent(key.id));
            }
            events.reserved.insert(key.id);
        }
        Ok(Self::new(id, label, TrackContent::Events(Box::new(events))))
    }

    fn new(id: TrackId, label: impl Into<SmolStr>, content: TrackContent) -> Self {
        Self {
            id,
            label: label.into(),
            height: 28.0,
            collapsed: false,
            muted: false,
            locked: false,
            parent: None,
            content,
        }
    }

    pub fn is_group(&self) -> bool {
        matches!(self.content, TrackContent::Group)
    }

    pub fn curve(&self) -> Option<&BezierCurve> {
        self.numeric_track().map(|track| &track.curve)
    }

    pub fn event_keys(&self) -> Option<&[EventKey]> {
        match &self.content {
            TrackContent::Events(track) => Some(&track.keys),
            _ => None,
        }
    }

    pub fn key_position(&self, id: KeyId) -> Option<[f64; 2]> {
        self.key_index(id).map(|index| self.position_at(index))
    }

    pub(crate) fn key_time_range(&self) -> Option<TimeRange> {
        match &self.content {
            TrackContent::Curve(track) => {
                let keys = track.curve.keys();
                TimeRange::new(keys.first()?.x(), keys.last()?.x())
            }
            TrackContent::Events(track) => {
                TimeRange::new(track.keys.first()?.time_secs, track.keys.last()?.time_secs)
            }
            TrackContent::Group => None,
        }
    }

    /// Sorted by time. Finding both edges of the slice takes logarithmic time.
    pub fn keys_in(&self, range: TimeRange) -> impl Iterator<Item = Keyframe> + '_ {
        let (curve, events) = match &self.content {
            TrackContent::Curve(track) => {
                let keys = track.curve.keys();
                let start = keys.partition_point(|key| key.x() < range.start());
                let end = keys.partition_point(|key| key.x() <= range.end());
                (&keys[start..end], &[][..])
            }
            TrackContent::Events(track) => {
                let keys = &track.keys;
                let start = keys.partition_point(|key| key.time_secs < range.start());
                let end = keys.partition_point(|key| key.time_secs <= range.end());
                (&[][..], &keys[start..end])
            }
            TrackContent::Group => (&[][..], &[][..]),
        };
        curve
            .iter()
            .map(|key| Keyframe {
                id: key.id.into(),
                time_secs: key.x(),
            })
            .chain(events.iter().map(|key| Keyframe {
                id: KeyId::Event(key.id),
                time_secs: key.time_secs,
            }))
    }

    pub(crate) fn numeric_track(&self) -> Option<&NumericTrack> {
        match &self.content {
            TrackContent::Curve(track) => Some(track),
            _ => None,
        }
    }

    pub(crate) fn key_index(&self, id: KeyId) -> Option<usize> {
        match (&self.content, id) {
            (TrackContent::Curve(track), KeyId::Curve(key)) => track.curve.key_index(key),
            (TrackContent::Events(track), KeyId::Event(key)) => track.indices.get(&key).copied(),
            _ => None,
        }
    }

    pub(crate) fn key_ids(&self) -> impl Iterator<Item = KeyId> + '_ {
        self.curve()
            .into_iter()
            .flat_map(|curve| curve.keys().iter().map(|key| key.id.into()))
            .chain(
                self.event_keys()
                    .unwrap_or_default()
                    .iter()
                    .map(|key| KeyId::Event(key.id)),
            )
    }

    pub(crate) fn position_at(&self, index: usize) -> [f64; 2] {
        match &self.content {
            TrackContent::Curve(track) => track.curve.keys()[index].position_f64(),
            TrackContent::Events(track) => [track.keys[index].time_secs, 0.0],
            TrackContent::Group => unreachable!("group tracks have no key indices"),
        }
    }

    pub(crate) fn can_move_keys(&self, positions: &[(usize, [f64; 2])]) -> bool {
        match &self.content {
            TrackContent::Curve(track) => track.curve.can_set_key_positions(positions),
            TrackContent::Events(track) => {
                let keys = &track.keys;
                positions
                    .iter()
                    .enumerate()
                    .all(|(offset, &(index, [time, _]))| {
                        let left = index.checked_sub(1).map(|left| {
                            if offset > 0 && positions[offset - 1].0 == left {
                                positions[offset - 1].1[0]
                            } else {
                                keys[left].time_secs
                            }
                        });
                        let moves_right = positions
                            .get(offset + 1)
                            .is_some_and(|next| next.0 == index + 1);
                        left.is_none_or(|left| left <= time)
                            && (moves_right
                                || keys
                                    .get(index + 1)
                                    .is_none_or(|right| time <= right.time_secs))
                    })
            }
            TrackContent::Group => false,
        }
    }

    pub(crate) fn move_keys(&mut self, positions: &[(usize, [f64; 2])]) {
        match &mut self.content {
            TrackContent::Curve(track) => {
                let applied = track.curve.set_key_positions(positions);
                debug_assert!(applied);
            }
            TrackContent::Events(track) => {
                for &(index, [time, _]) in positions {
                    track.keys[index].time_secs = time;
                }
            }
            TrackContent::Group => unreachable!("group tracks have no keys"),
        }
    }

    pub(crate) fn key_value_at(&self, index: usize) -> Option<TimelineKeyValue> {
        match &self.content {
            TrackContent::Curve(track) => {
                let key = track.curve.keys().get(index)?;
                Some(TimelineKeyValue::from_curve(
                    key,
                    track.held.contains(&key.id),
                ))
            }
            TrackContent::Events(track) => Some(TimelineKeyValue::Event {
                label: track.keys.get(index)?.label.clone(),
            }),
            TrackContent::Group => None,
        }
    }

    pub(crate) fn insertion_value(&self, time: f64) -> Option<TimelineKeyValue> {
        match &self.content {
            TrackContent::Curve(track) => {
                let keys = track.curve.keys();
                let next = keys.partition_point(|key| key.x() < time);
                let held = next
                    .checked_sub(1)
                    .filter(|_| next < keys.len())
                    .is_some_and(|left| track.held.contains(&keys[left].id));
                Some(TimelineKeyValue::Curve {
                    value: self.sample_curve_f64(time)?,
                    mode: TangentMode::Auto,
                    in_tangent: [0.0; 2],
                    out_tangent: [0.0; 2],
                    held,
                })
            }
            TrackContent::Events(_) => Some(TimelineKeyValue::Event {
                label: self.label.clone(),
            }),
            TrackContent::Group => None,
        }
    }

    /// Applies an insertion draft. The owner restores its gesture baseline on failure.
    pub(crate) fn insert_keys<'a>(
        &mut self,
        keys: impl Iterator<Item = (f64, &'a TimelineKeyValue)>,
        inserted: &mut Vec<TimelineSelectId>,
    ) -> Result<(), TimelineError> {
        match &mut self.content {
            TrackContent::Curve(track) => {
                for (time, value) in keys {
                    let id = value
                        .insert_curve(track, time)
                        .ok_or(TimelineError::InvalidPosition)?;
                    inserted.push(TimelineSelectId::Key(self.id, id.into()));
                }
            }
            TrackContent::Events(track) => {
                for (time_secs, value) in keys {
                    let TimelineKeyValue::Event { label } = value else {
                        return Err(TimelineError::Uneditable);
                    };
                    if !time_secs.is_finite() {
                        return Err(TimelineError::InvalidPosition);
                    }
                    let id = track.allocate_id().ok_or(TimelineError::InvalidPosition)?;
                    track.keys.push(EventKey {
                        id,
                        time_secs,
                        label: label.clone(),
                    });
                    inserted.push(TimelineSelectId::Key(self.id, KeyId::Event(id)));
                }
                track
                    .keys
                    .sort_by(|a, b| a.time_secs.total_cmp(&b.time_secs));
                track.reindex();
            }
            TrackContent::Group => return Err(TimelineError::Uneditable),
        }
        Ok(())
    }

    pub(crate) fn delete_keys(&mut self, selected: &FxHashSet<KeyId>) {
        match &mut self.content {
            TrackContent::Curve(track) => {
                for &id in selected {
                    if let KeyId::Curve(key) = id {
                        track.curve.delete_key(key);
                        track.held.remove(&key);
                    }
                }
            }
            TrackContent::Events(track) => {
                track
                    .keys
                    .retain(|key| !selected.contains(&KeyId::Event(key.id)));
                track.reindex();
            }
            TrackContent::Group => {}
        }
    }

    pub(crate) fn capture(&self) -> Option<TrackState> {
        match &self.content {
            TrackContent::Curve(track) => Some(TrackState::Curve {
                curve: track.curve.snapshot(),
                held: track.held.clone(),
            }),
            TrackContent::Events(track) => Some(TrackState::Events(track.keys.clone())),
            TrackContent::Group => None,
        }
    }

    pub(crate) fn restore(&mut self, state: &TrackState) {
        match (&mut self.content, state) {
            (TrackContent::Curve(track), TrackState::Curve { curve, held }) => {
                track.curve.restore(curve);
                track.held.clone_from(held);
            }
            (TrackContent::Events(track), TrackState::Events(state)) => track.restore(state),
            _ => unreachable!("a track edit preserves its channel kind"),
        }
    }
}

/// One shared timeline model. The host supplies a presentation order with each parent group
/// ahead of its descendants. Structural updates may rebuild the expanded order.
#[derive(Debug)]
pub struct TimelineSnapshot {
    pub(crate) tracks: Vec<TimelineTrack>,
    by_id: FxHashMap<TrackId, usize>,
    pub(crate) rows: Vec<usize>,
    row_indices: Vec<Option<usize>>,
    pub(crate) axis: VirtualAxis,
    pub(crate) loop_region: Option<LoopRegion>,
    pub(crate) markers: MarkerIndex,
}

impl TimelineSnapshot {
    pub fn new(tracks: Vec<TimelineTrack>) -> Result<Self, TimelineError> {
        let mut by_id: FxHashMap<_, usize> = FxHashMap::default();
        for (index, track) in tracks.iter().enumerate() {
            if !track.height.is_finite() || track.height <= 0.0 {
                return Err(TimelineError::InvalidHeight(track.id));
            }
            if let Some(parent) = track.parent
                && !by_id.get(&parent).is_some_and(|&i| tracks[i].is_group())
            {
                return Err(TimelineError::InvalidParent {
                    track: track.id,
                    parent,
                });
            }
            if by_id.insert(track.id, index).is_some() {
                return Err(TimelineError::DuplicateTrack(track.id));
            }
        }
        let (rows, row_indices, axis) =
            Self::expand(&tracks, &by_id).ok_or(TimelineError::AxisOverflow)?;
        Ok(Self {
            tracks,
            by_id,
            rows,
            row_indices,
            axis,
            loop_region: None,
            markers: MarkerIndex::default(),
        })
    }

    pub fn with_loop_region(mut self, region: LoopRegion) -> Result<Self, TimelineError> {
        region.range().ok_or(TimelineError::InvalidPosition)?;
        self.loop_region = Some(region);
        Ok(self)
    }

    pub fn with_markers(
        mut self,
        markers: impl IntoIterator<Item = TimelineMarker>,
    ) -> Result<Self, TimelineError> {
        for marker in markers {
            if !marker.time.is_finite() || self.marker(marker.id).is_some() {
                return Err(TimelineError::InvalidMarker(marker.id));
            }
            self.markers.set(marker.id, Some(marker));
        }
        Ok(self)
    }

    pub fn loop_region(&self) -> Option<LoopRegion> {
        self.loop_region
    }

    pub fn marker(&self, id: MarkerId) -> Option<&TimelineMarker> {
        self.markers.get(id)
    }

    pub fn markers_in(&self, time: TimeRange) -> impl Iterator<Item = &TimelineMarker> {
        self.markers.in_range(time)
    }

    pub fn track(&self, id: TrackId) -> Option<&TimelineTrack> {
        self.index(id).map(|index| &self.tracks[index])
    }

    pub fn tracks(&self) -> &[TimelineTrack] {
        &self.tracks
    }

    pub fn visible_track_count(&self) -> usize {
        self.rows.len()
    }

    pub fn content_height(&self) -> f64 {
        self.axis.total_size()
    }

    pub(crate) fn index(&self, id: TrackId) -> Option<usize> {
        self.by_id.get(&id).copied()
    }

    pub(crate) fn is_expanded(&self, index: usize) -> bool {
        self.row_indices[index].is_some()
    }

    pub(crate) fn row_index(&self, id: TrackId) -> Option<usize> {
        self.row_indices[self.index(id)?]
    }

    pub(crate) fn clamp_scroll(&self, scroll: f64, height: f64) -> f64 {
        scroll.clamp(0.0, self.axis.scroll_limit(height))
    }

    pub(crate) fn reading_anchor(
        &self,
        scroll: f64,
        height: f64,
    ) -> Option<ReadingAnchor<TrackId>> {
        let index = self
            .axis
            .lookup(scroll)
            .min(self.rows.len().checked_sub(1)?);
        let track = self.tracks[self.rows[index]].id;
        Some(ReadingAnchor::capture(
            &self.axis,
            scroll,
            height,
            ScrollAnchor::Start,
            index,
            track,
        ))
    }

    pub(crate) fn row_plan(&self, scroll: f64, height: f64) -> VirtualPlan {
        let frame = self.axis.begin_frame(scroll, height, ScrollAnchor::Start);
        self.axis.plan(&frame, 0, &[], &[])
    }

    pub(crate) fn row_range(&self, scroll: f64, height: f64) -> Range<usize> {
        self.row_plan(scroll, height).visible
    }

    pub(crate) fn set_collapsed(&mut self, id: TrackId, collapsed: bool) -> bool {
        let Some(index) = self.index(id) else {
            return false;
        };
        if !self.tracks[index].is_group() || self.tracks[index].collapsed == collapsed {
            return false;
        }
        self.tracks[index].collapsed = collapsed;
        let Some((rows, indices, axis)) = Self::expand(&self.tracks, &self.by_id) else {
            self.tracks[index].collapsed = !collapsed;
            return false;
        };
        (self.rows, self.row_indices, self.axis) = (rows, indices, axis);
        true
    }

    pub(crate) fn inherit_collapsed(&mut self, previous: &Self) -> Result<(), TimelineError> {
        let mut changed = false;
        for track in self.tracks.iter_mut().filter(|track| track.is_group()) {
            if let Some(old) = previous.track(track.id).filter(|old| old.is_group()) {
                changed |= track.collapsed != old.collapsed;
                track.collapsed = old.collapsed;
            }
        }
        if changed {
            (self.rows, self.row_indices, self.axis) =
                Self::expand(&self.tracks, &self.by_id).ok_or(TimelineError::AxisOverflow)?;
        }
        Ok(())
    }

    fn expand(
        tracks: &[TimelineTrack],
        by_id: &FxHashMap<TrackId, usize>,
    ) -> Option<(Vec<usize>, Vec<Option<usize>>, VirtualAxis)> {
        let mut rows = Vec::new();
        let mut indices: Vec<Option<usize>> = Vec::with_capacity(tracks.len());
        for (index, track) in tracks.iter().enumerate() {
            let visible = track.parent.is_none_or(|id| {
                let parent = by_id[&id];
                indices[parent].is_some() && !tracks[parent].collapsed
            });
            indices.push(visible.then(|| {
                let row = rows.len();
                rows.push(index);
                row
            }));
        }
        let heights = rows
            .iter()
            .map(|&index| f64::from(tracks[index].height))
            .collect();
        let axis = VirtualAxis::new(
            rows.len(),
            1,
            SizeModel::Variable(SegmentTree::new(heights)?),
        )?;
        Some((rows, indices, axis))
    }
}
