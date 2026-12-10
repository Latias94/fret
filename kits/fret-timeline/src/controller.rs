//! The shared interaction owner for both timeline panes.

mod authoring;
mod transport;

use std::cell::OnceCell;

use fret_canvas::{CurveKeyId, TangentMode, TangentSide};
use fret_core::{
    EditPhase, EditSession, Modifiers, SeatId, TransactionId, TransactionSink,
    behaviors::{
        CollectionTopology, ItemEligibility, SelectionCore, SelectionDelta, SelectionMode,
        SelectionOp,
    },
};
use fret_render::Rect;
use smallvec::SmallVec;

use crate::{
    CurveEditor, CurveTangentMode, DopeSheet, FrameRate, KeyId, TimeAxisTransform, TimeRange,
    TimeRangeBar, TimeSnapMode, TimelineChange, TimelineClipboard, TimelineDirection, TimelineEdit,
    TimelineError, TimelineSelectId, TimelineSnapshot, TimelineTransaction, TrackId,
    TransportGesture, ValueAxisTransform, ValueSnapMode,
    model::{TrackContent, TrackState},
};

pub use authoring::{TimelineKeyInput, TimelineKeyOutcome};
use transport::TransportDrag;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum TimelineMode {
    #[default]
    DopeSheet,
    CurveEditor,
    Split,
}

impl TimelineMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DopeSheet => "DopeSheet",
            Self::CurveEditor => "CurveEditor",
            Self::Split => "Split",
        }
    }
}

/// The pane receiving input. Split mode routes each gesture to one of its two panes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelinePane {
    DopeSheet,
    CurveEditor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScaleHandle {
    Start,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrubEvent {
    pub id: TransactionId,
    pub phase: EditPhase,
    pub time_secs: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TimelineCancel {
    Edit(TransactionId),
    Scrub(ScrubEvent),
    Transport(TransportGesture),
}

#[derive(Debug)]
pub struct TimelineController {
    pub(crate) snapshot: TimelineSnapshot,
    time_axis: TimeAxisTransform,
    value_axis: ValueAxisTransform,
    mode: TimelineMode,
    frame_rate: FrameRate,
    snap: TimeSnapMode,
    value_snap: ValueSnapMode,
    scroll: f64,
    track_viewport_height: f64,
    pub(crate) rows_revision: TransactionId,
    accepted_revision: Option<u64>,
    snapshot_revision: Option<u64>,
    playhead: f64,
    range_bar: Option<TimeRangeBar>,
    transport_gesture: Option<TransportGesture>,
    clipboard: TimelineClipboard,
    selection: SelectionCore<TimelineSelectId>,
    selection_delta: SelectionDelta<TimelineSelectId>,
    session: EditSession<(SeatId, Gesture), ()>,
    motion: Vec<(usize, [f64; 2])>,
}

#[derive(Debug)]
enum Gesture {
    Scrub {
        before: f64,
    },
    Edit {
        kind: EditKind,
        tracks: TrackBaselines,
    },
    Transport(TransportDrag),
}

type TrackBaselines = Vec<(usize, TrackState)>;

#[derive(Debug)]
enum EditKind {
    Keys {
        keys: Vec<DragKey>,
        time_axis: TimeAxisTransform,
        transform: DragTransform,
    },
    Tangent {
        track: usize,
        key: CurveKeyId,
        side: TangentSide,
    },
    Structural(TimelineEdit),
}

impl EditKind {
    fn into_edit(self) -> TimelineEdit {
        match self {
            Self::Keys {
                transform: DragTransform::Translate { .. },
                ..
            } => TimelineEdit::MoveKeys,
            Self::Keys {
                transform: DragTransform::Scale { .. },
                ..
            } => TimelineEdit::ScaleKeys,
            Self::Tangent { .. } => TimelineEdit::EditTangent,
            Self::Structural(edit) => edit,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum DragTransform {
    Translate {
        anchor: [f64; 2],
        grab: f64,
        value_grab: Option<(Rect, ValueAxisTransform, f64)>,
    },
    Scale {
        anchor: f64,
        grab: f64,
        pivot: f64,
    },
}

#[derive(Debug, Clone, Copy)]
struct DragKey {
    track: usize,
    index: usize,
    before: [f64; 2],
}

impl TimelineController {
    pub fn new(snapshot: TimelineSnapshot) -> Self {
        let playhead = snapshot
            .loop_region()
            .map_or(0.0, |region| region.clamp(0.0));
        Self {
            snapshot,
            time_axis: TimeAxisTransform::default(),
            value_axis: ValueAxisTransform::default(),
            mode: TimelineMode::default(),
            frame_rate: FrameRate::default(),
            snap: TimeSnapMode::default(),
            value_snap: ValueSnapMode::default(),
            scroll: 0.0,
            track_viewport_height: 0.0,
            rows_revision: TransactionId::allocate(),
            accepted_revision: None,
            snapshot_revision: None,
            playhead,
            range_bar: None,
            transport_gesture: None,
            clipboard: TimelineClipboard::default(),
            selection: SelectionCore::new(SelectionMode::Multiple),
            selection_delta: SelectionDelta::default(),
            session: EditSession::default(),
            motion: Vec::new(),
        }
    }

    pub fn snapshot(&self) -> &TimelineSnapshot {
        &self.snapshot
    }

    /// Records a successful host receipt before its canonical snapshot is available.
    /// Snapshots older than this revision cannot replace the optimistic document.
    pub fn accept_authoritative_revision(&mut self, revision: u64) {
        self.accepted_revision = self.accepted_revision.max(Some(revision));
    }

    /// Installs a host document revision, including canonical values after a commit or Undo.
    /// Surviving track and key IDs retain selection, and the reading position follows its track.
    /// Stale or duplicate revisions return `Ok(false)`. Retry a newer revision after an active
    /// gesture ends if it returns [`TimelineError::Busy`]. A Busy revision is known to be
    /// canonical and already supersedes earlier snapshots, even before it can be installed.
    pub fn sync_authoritative_snapshot(
        &mut self,
        revision: u64,
        mut snapshot: TimelineSnapshot,
    ) -> Result<bool, TimelineError> {
        if self
            .accepted_revision
            .is_some_and(|current| revision < current)
            || self.snapshot_revision == Some(revision)
        {
            return Ok(false);
        }
        self.accept_authoritative_revision(revision);
        self.ensure_idle()?;
        snapshot.inherit_collapsed(&self.snapshot)?;
        let height = self.track_viewport_height;
        let previous = &self.snapshot;
        let scroll = previous
            .reading_anchor(self.scroll, height)
            .map_or(0.0, |anchor| {
                let row = snapshot.row_index(anchor.key).or_else(|| {
                    (1..previous.rows.len()).find_map(|distance| {
                        let after = previous.rows.get(anchor.index + distance);
                        let before = anchor
                            .index
                            .checked_sub(distance)
                            .and_then(|index| previous.rows.get(index));
                        after
                            .into_iter()
                            .chain(before)
                            .find_map(|&index| snapshot.row_index(previous.tracks[index].id))
                    })
                });
                anchor.restore(&snapshot.axis, height, row)
            });
        self.selection.retain_with_topology(
            &SnapshotSelection::new(previous),
            &SnapshotSelection::new(&snapshot),
            &mut self.selection_delta,
            |_, _| true,
        );
        self.snapshot = snapshot;
        self.clamp_playhead();
        self.scroll = scroll;
        self.snapshot_revision = Some(revision);
        self.rows_revision = TransactionId::allocate();
        Ok(true)
    }

    pub fn time_axis(&self) -> &TimeAxisTransform {
        &self.time_axis
    }

    pub fn time_axis_mut(&mut self) -> &mut TimeAxisTransform {
        &mut self.time_axis
    }

    pub fn value_axis(&self) -> &ValueAxisTransform {
        &self.value_axis
    }

    pub fn value_axis_mut(&mut self) -> &mut ValueAxisTransform {
        &mut self.value_axis
    }

    pub fn selection(&self) -> &SelectionCore<TimelineSelectId> {
        &self.selection
    }

    pub fn set_mode(&mut self, mode: TimelineMode) {
        self.mode = mode;
    }

    pub fn mode(&self) -> TimelineMode {
        self.mode
    }

    pub fn set_frame_rate(&mut self, rate: FrameRate) {
        self.frame_rate = rate;
    }

    pub fn frame_rate(&self) -> FrameRate {
        self.frame_rate
    }

    pub fn set_snap_mode(&mut self, snap: TimeSnapMode) {
        self.snap = snap;
    }

    pub fn set_value_snap_mode(&mut self, snap: ValueSnapMode) {
        self.value_snap = snap;
    }

    /// Zooms both axes about the pointer as one viewport update. A factor of one leaves
    /// that axis at its current scale. The time transform is shared by both panes.
    pub fn zoom_curve_at(&mut self, pane: Rect, [x, y]: [f64; 2], [time, value]: [f64; 2]) -> bool {
        if self.session.is_active() {
            return false;
        }
        let mut time_axis = self.time_axis;
        let mut value_axis = self.value_axis;
        if !time_axis.zoom_at(x, time) || !value_axis.zoom_at(pane, y, value) {
            return false;
        }
        (self.time_axis, self.value_axis) = (time_axis, value_axis);
        true
    }

    /// Supplies the laid-out track height before handling scroll input. Resizing clamps the
    /// current offset to the new virtual range.
    pub fn set_track_viewport_height(&mut self, height: f64) -> bool {
        if !height.is_finite() || height < 0.0 {
            return false;
        }
        self.track_viewport_height = height;
        self.scroll = self.snapshot.clamp_scroll(self.scroll, height);
        true
    }

    /// Sets the scroll offset using the last supplied track viewport height.
    pub fn set_scroll_offset(&mut self, scroll: f64) -> bool {
        if !scroll.is_finite() {
            return false;
        }
        self.scroll = self
            .snapshot
            .clamp_scroll(scroll, self.track_viewport_height);
        true
    }

    pub fn scroll_offset(&self) -> f64 {
        self.scroll
    }

    pub fn set_track_collapsed(&mut self, group: TrackId, collapsed: bool) -> bool {
        if self.session.is_active() {
            return false;
        }
        let height = self.track_viewport_height;
        let anchor = self.snapshot.reading_anchor(self.scroll, height);
        if !self.snapshot.set_collapsed(group, collapsed) {
            return false;
        }
        self.scroll = anchor.map_or(0.0, |anchor| {
            let row = self
                .snapshot
                .row_index(anchor.key)
                .or_else(|| self.snapshot.row_index(group));
            anchor.restore(&self.snapshot.axis, height, row)
        });
        self.rows_revision = TransactionId::allocate();
        true
    }

    pub fn dope_sheet(&self, bounds: Rect) -> DopeSheet<'_> {
        DopeSheet::new(self, bounds)
    }

    pub fn curve_editor(&self, bounds: Rect, track_viewport_height: f64) -> CurveEditor<'_> {
        CurveEditor::new(self, bounds, track_viewport_height)
    }

    pub fn playhead(&self) -> f64 {
        self.playhead
    }

    /// Seeks to a time, clamping to the enabled loop region.
    pub fn set_playhead(&mut self, time_secs: f64) -> bool {
        if !time_secs.is_finite() || self.has_playhead_capture() {
            return false;
        }
        self.playhead = self.clamp_to_loop(time_secs);
        true
    }

    /// Accepts a host-supplied playback position, wrapping at an enabled loop's end.
    pub fn preview_playback(&mut self, time_secs: f64) -> bool {
        if !time_secs.is_finite() || self.has_playhead_capture() {
            return false;
        }
        self.playhead = self
            .snapshot
            .loop_region()
            .map_or(time_secs, |region| region.wrap(time_secs));
        true
    }

    pub fn active_transaction(&self) -> Option<TransactionId> {
        self.session.active_tx()
    }

    pub fn edit_phase(&self) -> Option<EditPhase> {
        self.session.phase()
    }

    /// Starts a playhead scrub for the primary seat.
    pub fn begin_scrub(&mut self, screen_x: f64) -> Result<ScrubEvent, TimelineError> {
        self.begin_scrub_for_seat(SeatId::PRIMARY, screen_x)
    }

    /// Starts a playhead scrub owned by `seat`.
    pub fn begin_scrub_for_seat(
        &mut self,
        seat: SeatId,
        screen_x: f64,
    ) -> Result<ScrubEvent, TimelineError> {
        self.ensure_idle()?;
        let time = self
            .snapped_screen_time(screen_x)
            .ok_or(TimelineError::InvalidPosition)?;
        let id = self.begin(
            seat,
            Gesture::Scrub {
                before: self.playhead,
            },
        );
        self.playhead = time;
        Ok(self.scrub_event(id, EditPhase::Begin))
    }

    pub fn scrub_to(&mut self, id: TransactionId, screen_x: f64) -> Option<ScrubEvent> {
        if !matches!(self.session.baseline(), Some((_, Gesture::Scrub { .. }))) {
            return None;
        }
        let time = self.snapped_screen_time(screen_x)?;
        self.session.update_live(id, ()).then(|| {
            self.playhead = time;
            self.scrub_event(id, EditPhase::Live)
        })
    }

    pub fn commit_scrub(&mut self, id: TransactionId) -> Option<ScrubEvent> {
        if !matches!(self.session.baseline(), Some((_, Gesture::Scrub { .. }))) {
            return None;
        }
        self.session.commit(id)?;
        Some(self.scrub_event(id, EditPhase::Commit))
    }

    fn snapped_screen_time(&self, x: f64) -> Option<f64> {
        let time = self
            .snap
            .snap(self.time_axis.screen_to_time(x), self.frame_rate);
        time.is_finite().then(|| self.clamp_to_loop(time))
    }

    fn scrub_event(&self, id: TransactionId, phase: EditPhase) -> ScrubEvent {
        ScrubEvent {
            id,
            phase,
            time_secs: self.playhead,
        }
    }

    /// Shift, Ctrl, and Meta toggle membership. A plain click replaces it.
    pub fn select(&mut self, seat: SeatId, id: TimelineSelectId, modifiers: Modifiers) -> bool {
        let Some(track) = self.snapshot.index(id.track()) else {
            return false;
        };
        if !self.snapshot.is_expanded(track) {
            return false;
        }
        if let TimelineSelectId::Key(_, key) = id
            && self.snapshot.tracks[track].key_index(key).is_none()
        {
            return false;
        }
        self.select_live(seat, id, selection_op(modifiers));
        true
    }

    pub fn clear_selection(&mut self) {
        self.selection.clear(&mut self.selection_delta);
        self.invalidate_selected_rows();
    }

    /// Applies one completed marquee. Its geometry and all candidates are in surface coordinates.
    pub fn select_marquee(
        &mut self,
        seat: SeatId,
        pane: TimelinePane,
        bounds: Rect,
        marquee: Rect,
        modifiers: Modifiers,
    ) {
        let targets = match pane {
            TimelinePane::DopeSheet => self.dope_sheet(bounds).marquee(marquee),
            TimelinePane::CurveEditor => self
                .curve_editor(bounds, self.curve_row_height(bounds))
                .marquee(marquee),
        };
        let Some(targets) = targets else {
            return;
        };
        let op = selection_op(modifiers);
        if op == SelectionOp::Replace {
            self.clear_selection();
        }
        self.selection_delta.clear();
        for id in targets {
            if op == SelectionOp::Toggle {
                self.select_live(seat, id, op);
            } else {
                self.selection
                    .add(&id, &SelectionTarget(id), &mut self.selection_delta);
                self.invalidate_selected_rows();
            }
        }
    }

    fn curve_row_height(&self, bounds: Rect) -> f64 {
        if self.mode == TimelineMode::Split && self.track_viewport_height > 0.0 {
            self.track_viewport_height
        } else {
            f64::from(bounds.height)
        }
    }

    fn select_live(&mut self, seat: SeatId, id: TimelineSelectId, op: SelectionOp) {
        self.selection.select(
            seat,
            &id,
            op,
            &SelectionTarget(id),
            &mut self.selection_delta,
        );
        self.invalidate_selected_rows();
    }

    fn invalidate_selected_rows(&mut self) {
        if self
            .selection_delta
            .added
            .iter()
            .chain(&self.selection_delta.removed)
            .any(|id| matches!(id, TimelineSelectId::Track(_)))
        {
            self.rows_revision = TransactionId::allocate();
        }
    }

    /// Starts a DopeSheet drag for the primary seat. A selected key moves with its group.
    pub fn begin_key_drag(
        &mut self,
        anchor: TimelineSelectId,
        screen_x: f64,
    ) -> Result<TransactionId, TimelineError> {
        self.begin_key_drag_for_seat(SeatId::PRIMARY, anchor, screen_x)
    }

    /// Starts a DopeSheet drag for `seat`. Dragging a selected key moves the selection as a group.
    pub fn begin_key_drag_for_seat(
        &mut self,
        seat: SeatId,
        anchor: TimelineSelectId,
        screen_x: f64,
    ) -> Result<TransactionId, TimelineError> {
        self.begin_translation(seat, anchor, screen_x, None)
    }

    /// Starts a CurveEditor drag for the primary seat with time and value deltas from the pointer.
    pub fn begin_curve_key_drag(
        &mut self,
        anchor: TimelineSelectId,
        pointer: [f64; 2],
        pane: Rect,
    ) -> Result<TransactionId, TimelineError> {
        self.begin_curve_key_drag_for_seat(SeatId::PRIMARY, anchor, pointer, pane)
    }

    /// Starts a CurveEditor drag for `seat` with time and value deltas from the initial pointer.
    pub fn begin_curve_key_drag_for_seat(
        &mut self,
        seat: SeatId,
        anchor: TimelineSelectId,
        pointer: [f64; 2],
        pane: Rect,
    ) -> Result<TransactionId, TimelineError> {
        if !matches!(anchor, TimelineSelectId::Key(_, KeyId::Curve(_))) {
            return Err(TimelineError::Uneditable);
        }
        let value = self.value_axis.screen_to_value(pane, pointer[1]);
        if !value.is_finite() {
            return Err(TimelineError::InvalidPosition);
        }
        self.begin_translation(
            seat,
            anchor,
            pointer[0],
            Some((pane, self.value_axis, value)),
        )
    }

    fn begin_translation(
        &mut self,
        seat: SeatId,
        id: TimelineSelectId,
        screen_x: f64,
        value_grab: Option<(Rect, ValueAxisTransform, f64)>,
    ) -> Result<TransactionId, TimelineError> {
        self.ensure_idle()?;
        let target = self.drag_key(id).ok_or(TimelineError::Uneditable)?;
        let grab = self.time_axis.screen_to_time(screen_x);
        if !grab.is_finite() {
            return Err(TimelineError::InvalidPosition);
        }
        if !self.selection.contains(&id) {
            self.select_live(seat, id, SelectionOp::Replace);
        }
        let transform = DragTransform::Translate {
            anchor: target.before,
            grab,
            value_grab,
        };
        Ok(self.begin_key_edit(seat, self.selected_keys(), transform))
    }

    pub fn selected_time_range(&self) -> Option<TimeRange> {
        key_extent(self.selection.iter().filter_map(|&id| self.drag_key(id)))
    }

    /// Scales the selected keys for the primary seat about the opposite edge of their time extent.
    pub fn begin_key_scale(
        &mut self,
        handle: ScaleHandle,
        screen_x: f64,
    ) -> Result<TransactionId, TimelineError> {
        self.begin_key_scale_for_seat(SeatId::PRIMARY, handle, screen_x)
    }

    /// Scales the selected keys for `seat` about the opposite edge of their Begin time extent.
    pub fn begin_key_scale_for_seat(
        &mut self,
        seat: SeatId,
        handle: ScaleHandle,
        screen_x: f64,
    ) -> Result<TransactionId, TimelineError> {
        self.ensure_idle()?;
        let keys = self.selected_keys();
        let extent = key_extent(keys.iter().copied()).ok_or(TimelineError::Uneditable)?;
        let (anchor, pivot) = match handle {
            ScaleHandle::Start => (extent.start(), extent.end()),
            ScaleHandle::End => (extent.end(), extent.start()),
        };
        let grab = self.time_axis.screen_to_time(screen_x);
        if !grab.is_finite() || anchor == pivot {
            return Err(TimelineError::InvalidPosition);
        }
        Ok(self.begin_key_edit(
            seat,
            keys,
            DragTransform::Scale {
                anchor,
                grab,
                pivot,
            },
        ))
    }

    fn begin_key_edit(
        &mut self,
        seat: SeatId,
        keys: Vec<DragKey>,
        transform: DragTransform,
    ) -> TransactionId {
        let tracks = keys.iter().map(|key| key.track);
        let tracks = self.capture_tracks(tracks);
        self.motion.clear();
        self.motion.reserve(keys.len());
        self.begin(
            seat,
            Gesture::Edit {
                kind: EditKind::Keys {
                    keys,
                    time_axis: self.time_axis,
                    transform,
                },
                tracks,
            },
        )
    }

    /// Updates a drag or scale using the axes captured at Begin. An out-of-domain or colliding
    /// time retains the last valid draft for every selected key. Translation snaps one anchor
    /// and preserves spacing.
    pub fn drag_keys(&mut self, id: TransactionId, pointer: [f64; 2]) -> bool {
        let Some((
            _,
            Gesture::Edit {
                kind:
                    EditKind::Keys {
                        keys,
                        time_axis,
                        transform,
                    },
                ..
            },
        )) = self.session.baseline()
        else {
            return false;
        };
        if self.session.active_tx() != Some(id) {
            return false;
        }
        let time = time_axis.screen_to_time(pointer[0]);
        let snap = |anchor, grab| {
            if time == grab {
                anchor
            } else {
                self.snap.snap(anchor + (time - grab), self.frame_rate)
            }
        };
        let (origin, scale, dt, dv) = match *transform {
            DragTransform::Translate {
                anchor: [anchor, value],
                grab,
                value_grab,
            } => (
                0.0,
                1.0,
                snap(anchor, grab) - anchor,
                value_grab.map_or(0.0, |(pane, axis, start)| {
                    let current = axis.screen_to_value(pane, pointer[1]);
                    if current == start {
                        0.0
                    } else {
                        self.value_snap.snap(value + (current - start)) - value
                    }
                }),
            ),
            DragTransform::Scale {
                anchor,
                grab,
                pivot,
            } => (
                pivot,
                (snap(anchor, grab) - pivot) / (anchor - pivot),
                0.0,
                0.0,
            ),
        };
        if ![scale, dt, dv].into_iter().all(f64::is_finite) || scale <= 0.0 {
            return false;
        }
        self.motion.clear();
        for key in keys {
            let track = &self.snapshot.tracks[key.track];
            let [time, value] = key.before;
            let time = if scale == 1.0 {
                time + dt
            } else {
                (time - origin).mul_add(scale, origin)
            };
            // Event keys have no Y coordinate.
            let target = [
                time,
                if track.curve().is_some() {
                    value + dv
                } else {
                    value
                },
            ];
            if !target.into_iter().all(f64::is_finite) {
                return false;
            }
            self.motion.push((key.index, target));
        }
        if !key_batches(keys, &self.motion)
            .all(|(track, positions)| self.snapshot.tracks[track].can_move_keys(positions))
        {
            return false;
        }
        for (track, positions) in key_batches(keys, &self.motion) {
            self.snapshot.tracks[track].move_keys(positions);
        }
        self.session.update_live(id, ())
    }

    /// Starts a tangent edit for the primary seat.
    pub fn begin_tangent_edit(
        &mut self,
        track: TrackId,
        key: CurveKeyId,
        side: TangentSide,
    ) -> Result<TransactionId, TimelineError> {
        self.begin_tangent_edit_for_seat(SeatId::PRIMARY, track, key, side)
    }

    /// Starts a tangent edit owned by `seat`.
    pub fn begin_tangent_edit_for_seat(
        &mut self,
        seat: SeatId,
        track: TrackId,
        key: CurveKeyId,
        side: TangentSide,
    ) -> Result<TransactionId, TimelineError> {
        self.ensure_idle()?;
        let target = self
            .drag_key(TimelineSelectId::Key(track, key.into()))
            .ok_or(TimelineError::Uneditable)?;
        let tracks = self.capture_tracks([target.track]);
        Ok(self.begin(
            seat,
            Gesture::Edit {
                kind: EditKind::Tangent {
                    track: target.track,
                    key,
                    side,
                },
                tracks,
            },
        ))
    }

    pub fn set_tangent_mode(&mut self, id: TransactionId, mode: CurveTangentMode) -> bool {
        let Some((track, key, _)) = self.tangent_target(id) else {
            return false;
        };
        let TrackContent::Curve(track) = &mut self.snapshot.tracks[track].content else {
            return false;
        };
        if let Some(mode) = mode.canvas_mode() {
            track.held.remove(&key);
            track.curve.set_tangent_mode(key, mode);
        } else {
            track.held.insert(key);
        }
        self.session.update_live(id, ())
    }

    /// Offsets are measured from the key in seconds and value units. Dragging a derived handle
    /// switches it to Aligned and keeps the edit under the same transaction ID.
    pub fn drag_tangent(&mut self, id: TransactionId, offset: [f64; 2]) -> bool {
        let Some((index, key, side)) = self.tangent_target(id) else {
            return false;
        };
        if !offset.into_iter().all(f64::is_finite) {
            return false;
        }
        let track = &mut self.snapshot.tracks[index];
        let Some(key_index) = track.key_index(key.into()) else {
            return false;
        };
        let TrackContent::Curve(track) = &mut track.content else {
            return false;
        };
        if track.held.remove(&key)
            || matches!(
                track.curve.keys()[key_index].mode,
                TangentMode::Auto | TangentMode::Linear
            )
        {
            track.curve.set_tangent_mode(key, TangentMode::Linked);
        }
        track.curve.drag_tangent(key, side, offset) && self.session.update_live(id, ())
    }

    /// Submits a changed gesture once. Sink rejection restores all affected tracks together.
    /// Record the revision of a versioned receipt with [`Self::accept_authoritative_revision`]
    /// and feed host-normalized values back through [`Self::sync_authoritative_snapshot`].
    pub fn commit_edit<S: TransactionSink<TimelineTransaction>>(
        &mut self,
        id: TransactionId,
        sink: &mut S,
    ) -> Result<Option<S::Receipt>, S::Rejection> {
        if !matches!(self.session.baseline(), Some((_, Gesture::Edit { .. }))) {
            return Ok(None);
        }
        let Some(((_, Gesture::Edit { kind, tracks }), ())) = self.session.commit(id) else {
            return Ok(None);
        };
        let edit = kind.into_edit();
        let changes: SmallVec<[_; 2]> = tracks
            .iter()
            .filter_map(|(index, before)| {
                let track = &self.snapshot.tracks[*index];
                TimelineChange::between(track.id, before, track.capture()?)
            })
            .collect();
        if changes.is_empty() {
            return Ok(None);
        }
        let changes_keys = edit.changes_key_membership();
        match sink.apply(TimelineTransaction::new(id, edit, changes)) {
            Ok(receipt) => {
                if changes_keys {
                    self.prune_key_selection();
                }
                Ok(Some(receipt))
            }
            Err(rejection) => {
                self.restore_tracks(&tracks);
                Err(rejection)
            }
        }
    }

    /// Commits a gesture to a versioned host and immediately records its accepted revision.
    pub fn commit_edit_with_revision<S: TransactionSink<TimelineTransaction>>(
        &mut self,
        id: TransactionId,
        sink: &mut S,
        revision: impl FnOnce(&S::Receipt) -> u64,
    ) -> Result<Option<S::Receipt>, S::Rejection> {
        let receipt = self.commit_edit(id, sink)?;
        if let Some(receipt) = &receipt {
            self.accept_authoritative_revision(revision(receipt));
        }
        Ok(receipt)
    }

    /// Cancels only the matching gesture. Use this on pointer-capture loss or mount retirement.
    pub fn cancel(&mut self, id: TransactionId) -> Option<TimelineCancel> {
        let (_, gesture) = self.session.cancel(id)?;
        match gesture {
            Gesture::Scrub { before } => {
                self.playhead = before;
                Some(TimelineCancel::Scrub(
                    self.scrub_event(id, EditPhase::Cancel),
                ))
            }
            Gesture::Edit { tracks, .. } => {
                self.restore_tracks(&tracks);
                Some(TimelineCancel::Edit(id))
            }
            Gesture::Transport(gesture) => Some(TimelineCancel::Transport(
                self.cancel_transport(id, gesture),
            )),
        }
    }

    /// Projects a host Undo or Redo entry into the shared model.
    pub fn apply_transaction(
        &mut self,
        transaction: &TimelineTransaction,
        direction: TimelineDirection,
    ) -> Result<(), TimelineError> {
        self.ensure_idle()?;
        self.snapshot.replay_transaction(transaction, direction)?;
        if transaction.edit().changes_key_membership() {
            self.prune_key_selection();
        }
        if matches!(transaction.edit(), TimelineEdit::EditLoop(_)) {
            self.clamp_playhead();
        }
        Ok(())
    }

    fn prune_key_selection(&mut self) {
        let mut topology = SnapshotSelection::new(&self.snapshot);
        topology.order = OnceCell::from(Vec::new());
        self.selection.retain_with_topology(
            &topology,
            &topology,
            &mut self.selection_delta,
            |_, _| true,
        );
    }

    fn ensure_idle(&self) -> Result<(), TimelineError> {
        if self.session.is_active() {
            Err(TimelineError::Busy)
        } else {
            Ok(())
        }
    }

    fn begin(&mut self, seat: SeatId, gesture: Gesture) -> TransactionId {
        let id = TransactionId::allocate();
        let began = self.session.begin(id, (seat, gesture), ());
        debug_assert!(began);
        id
    }

    fn tangent_target(&self, id: TransactionId) -> Option<(usize, CurveKeyId, TangentSide)> {
        if self.session.active_tx() != Some(id) {
            return None;
        }
        let (_, gesture) = self.session.baseline()?;
        match gesture {
            Gesture::Edit {
                kind: EditKind::Tangent { track, key, side },
                ..
            } => Some((*track, *key, *side)),
            _ => None,
        }
    }

    fn drag_key(&self, id: TimelineSelectId) -> Option<DragKey> {
        let key = self.visible_key(id)?;
        (!self.snapshot.tracks[key.track].locked).then_some(key)
    }

    fn visible_key(&self, id: TimelineSelectId) -> Option<DragKey> {
        let TimelineSelectId::Key(track, key) = id else {
            return None;
        };
        let track = self.snapshot.index(track)?;
        let model = &self.snapshot.tracks[track];
        if !self.snapshot.is_expanded(track) {
            return None;
        }
        let index = model.key_index(key)?;
        Some(DragKey {
            track,
            index,
            before: model.position_at(index),
        })
    }

    fn selected_keys(&self) -> Vec<DragKey> {
        let mut keys: Vec<_> = self
            .selection
            .iter()
            .filter_map(|&id| self.drag_key(id))
            .collect();
        keys.sort_unstable_by_key(|key| (key.track, key.index));
        keys
    }

    fn capture_tracks(&self, indices: impl IntoIterator<Item = usize>) -> TrackBaselines {
        let mut previous = None;
        indices
            .into_iter()
            .filter_map(|index| {
                if previous.replace(index) == Some(index) {
                    return None;
                }
                self.snapshot.tracks[index]
                    .capture()
                    .map(|state| (index, state))
            })
            .collect()
    }

    fn restore_tracks(&mut self, tracks: &TrackBaselines) {
        for (index, state) in tracks {
            self.snapshot.tracks[*index].restore(state);
        }
    }
}

type KeyPositions<'a> = &'a [(usize, [f64; 2])];

fn key_batches<'a>(
    keys: &'a [DragKey],
    mut positions: KeyPositions<'a>,
) -> impl Iterator<Item = (usize, KeyPositions<'a>)> {
    keys.chunk_by(|left, right| left.track == right.track)
        .map(move |group| {
            let (batch, rest) = positions.split_at(group.len());
            positions = rest;
            (group[0].track, batch)
        })
}

fn key_extent(keys: impl IntoIterator<Item = DragKey>) -> Option<TimeRange> {
    let (start, end) =
        keys.into_iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(start, end), key| {
                let time = key.before[0];
                (start.min(time), end.max(time))
            });
    TimeRange::new(start, end)
}

fn selection_op(modifiers: Modifiers) -> SelectionOp {
    if modifiers.shift || modifiers.ctrl || modifiers.meta {
        SelectionOp::Toggle
    } else {
        SelectionOp::Replace
    }
}

struct SelectionTarget(TimelineSelectId);

impl CollectionTopology<TimelineSelectId> for SelectionTarget {
    fn eligibility(&self, key: &TimelineSelectId) -> ItemEligibility {
        if *key == self.0 {
            ItemEligibility::all()
        } else {
            ItemEligibility::empty()
        }
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a TimelineSelectId>
    where
        TimelineSelectId: 'a,
    {
        std::iter::once(&self.0)
    }
}

struct SnapshotSelection<'a> {
    snapshot: &'a TimelineSnapshot,
    order: OnceCell<Vec<TimelineSelectId>>,
}

impl<'a> SnapshotSelection<'a> {
    fn new(snapshot: &'a TimelineSnapshot) -> Self {
        Self {
            snapshot,
            order: OnceCell::new(),
        }
    }
}

impl CollectionTopology<TimelineSelectId> for SnapshotSelection<'_> {
    fn eligibility(&self, id: &TimelineSelectId) -> ItemEligibility {
        let Some(index) = self.snapshot.index(id.track()) else {
            return ItemEligibility::empty();
        };
        if let TimelineSelectId::Key(_, key) = id
            && self.snapshot.tracks[index].key_index(*key).is_none()
        {
            return ItemEligibility::empty();
        }
        if self.snapshot.is_expanded(index) {
            ItemEligibility::all()
        } else {
            ItemEligibility::EXISTS
        }
    }

    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a TimelineSelectId>
    where
        TimelineSelectId: 'a,
    {
        self.order
            .get_or_init(|| {
                self.snapshot
                    .rows
                    .iter()
                    .flat_map(|&index| {
                        let track = &self.snapshot.tracks[index];
                        std::iter::once(TimelineSelectId::Track(track.id)).chain(
                            track
                                .key_ids()
                                .map(|key| TimelineSelectId::Key(track.id, key)),
                        )
                    })
                    .collect()
            })
            .iter()
    }
}
