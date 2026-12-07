//! Stable track and key identities, with a prefix index over the expanded track order.

use std::ops::Range;

use fret_base::{ReadingAnchor, ScrollAnchor, SegmentTree, SizeModel, VirtualAxis, VirtualPlan};
use fret_canvas::{BezierCurve, CurveKeyId, CurveSnapshot};
use rustc_hash::{FxHashMap, FxHashSet};
use smol_str::SmolStr;
use thiserror::Error;

use crate::TimeRange;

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
    event_indices: FxHashMap<u64, usize>,
}

#[derive(Debug)]
pub(crate) enum TrackContent {
    Group,
    Curve(Box<NumericTrack>),
    Events(Vec<EventKey>),
}

#[derive(Debug)]
pub(crate) struct NumericTrack {
    pub(crate) curve: BezierCurve,
    // Each entry holds the segment starting at that key.
    pub(crate) held: FxHashSet<CurveKeyId>,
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
        Self::new(id, label, TrackContent::Group, FxHashMap::default())
    }

    pub fn numeric(id: TrackId, label: impl Into<SmolStr>, mut curve: BezierCurve) -> Self {
        // Adoption starts from the displayed values and retires any Canvas-local gesture.
        curve.finalize_gesture();
        let numeric = NumericTrack {
            curve,
            held: FxHashSet::default(),
        };
        Self::new(
            id,
            label,
            TrackContent::Curve(Box::new(numeric)),
            FxHashMap::default(),
        )
    }

    pub fn events(
        id: TrackId,
        label: impl Into<SmolStr>,
        mut keys: Vec<EventKey>,
    ) -> Result<Self, TimelineError> {
        keys.sort_by(|left, right| left.time_secs.total_cmp(&right.time_secs));
        let mut indices = FxHashMap::default();
        for (index, key) in keys.iter().enumerate() {
            if !key.time_secs.is_finite() || indices.insert(key.id, index).is_some() {
                return Err(TimelineError::InvalidEvent(key.id));
            }
        }
        Ok(Self::new(id, label, TrackContent::Events(keys), indices))
    }

    fn new(
        id: TrackId,
        label: impl Into<SmolStr>,
        content: TrackContent,
        event_indices: FxHashMap<u64, usize>,
    ) -> Self {
        Self {
            id,
            label: label.into(),
            height: 28.0,
            collapsed: false,
            muted: false,
            locked: false,
            parent: None,
            content,
            event_indices,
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
            TrackContent::Events(keys) => Some(keys),
            _ => None,
        }
    }

    pub fn key_position(&self, id: KeyId) -> Option<[f64; 2]> {
        self.key_index(id).map(|index| self.position_at(index))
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
            TrackContent::Events(keys) => {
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
        match id {
            KeyId::Curve(key) => self.curve()?.key_index(key),
            KeyId::Event(key) => self.event_indices.get(&key).copied(),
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
            TrackContent::Events(keys) => [keys[index].time_secs, 0.0],
            TrackContent::Group => unreachable!("group tracks have no key indices"),
        }
    }

    pub(crate) fn can_move_keys(&self, positions: &[(usize, [f64; 2])]) -> bool {
        match &self.content {
            TrackContent::Curve(track) => track.curve.can_set_key_positions(positions),
            TrackContent::Events(keys) => {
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
            TrackContent::Events(keys) => {
                for &(index, [time, _]) in positions {
                    keys[index].time_secs = time;
                }
            }
            TrackContent::Group => unreachable!("group tracks have no keys"),
        }
    }

    pub(crate) fn capture(&self) -> Option<TrackState> {
        match &self.content {
            TrackContent::Curve(track) => Some(TrackState::Curve {
                curve: track.curve.snapshot(),
                held: track.held.clone(),
            }),
            TrackContent::Events(keys) => Some(TrackState::Events(keys.clone())),
            TrackContent::Group => None,
        }
    }

    pub(crate) fn restore(&mut self, state: &TrackState) {
        match (&mut self.content, state) {
            (TrackContent::Curve(track), TrackState::Curve { curve, held }) => {
                track.curve.restore(curve);
                track.held.clone_from(held);
            }
            (TrackContent::Events(keys), TrackState::Events(state)) => keys.clone_from(state),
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
        })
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
