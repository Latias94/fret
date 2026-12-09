//! Keyboard routing and atomic key authoring commands.

use fret_core::{
    EditSession, KeyCode, Modifiers, NavDirection, SeatId, TransactionId, TransactionSink,
    behaviors::SelectionOp,
};
use fret_render::Rect;
use rustc_hash::FxHashSet;

use crate::{
    ClipboardKey, KeyId, TimeRange, TimelineClipboard, TimelineCommandError, TimelineEdit,
    TimelineError, TimelineKeyValue, TimelineSelectId, TimelineTrack, TimelineTransaction, TrackId,
    dopesheet::right,
};

use super::{
    DragKey, EditKind, Gesture, SelectionTarget, TimelineCancel, TimelineController, TimelinePane,
    key_extent,
};

#[derive(Debug, Clone, Copy)]
pub struct TimelineKeyInput<'a> {
    pub key: &'a KeyCode,
    pub modifiers: Modifiers,
    pub seat: SeatId,
    pub pane: TimelinePane,
    pub bounds: Rect,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TimelineKeyOutcome<Receipt> {
    Ignored,
    Handled,
    Cancelled(TimelineCancel),
    Playhead(f64),
    Framed,
    Copied(usize),
    Committed(Receipt),
}

struct Insertion {
    track: usize,
    time: f64,
    value: TimelineKeyValue,
}

impl TimelineController {
    /// Routes a focused pane's keyboard input. Escape cancels an edit owned by the input seat.
    /// Playhead outcomes carry a host seek intent.
    pub fn handle_key<S: TransactionSink<TimelineTransaction>>(
        &mut self,
        input: TimelineKeyInput<'_>,
        sink: &mut S,
    ) -> Result<TimelineKeyOutcome<S::Receipt>, TimelineCommandError<S::Rejection>> {
        use TimelineKeyOutcome as Outcome;

        if input.key == &KeyCode::Escape {
            let cancelled = match &self.session {
                EditSession::Active {
                    tx,
                    baseline: (seat, _),
                    ..
                } if *seat == input.seat => self.cancel(*tx),
                _ => None,
            };
            return Ok(cancelled.map_or(Outcome::Ignored, Outcome::Cancelled));
        }
        if self.session.is_active() || input.modifiers.alt {
            return Ok(Outcome::Ignored);
        }
        let primary = input.modifiers.ctrl || input.modifiers.meta;
        let receipt = match input.key {
            KeyCode::Character(key) if primary && key.eq_ignore_ascii_case("d") => {
                self.duplicate_selected_keys(input.seat, sink)?
            }
            KeyCode::Character(key) if primary && key.eq_ignore_ascii_case("c") => {
                let count = self.copy_selected_keys()?;
                return Ok(if count == 0 {
                    Outcome::Handled
                } else {
                    Outcome::Copied(count)
                });
            }
            KeyCode::Character(key) if primary && key.eq_ignore_ascii_case("v") => {
                self.paste_keys(input.seat, sink)?
            }
            _ if primary => return Ok(Outcome::Ignored),
            KeyCode::Backspace | KeyCode::Delete => self.delete_selected_keys(sink)?,
            KeyCode::Insert => self.insert_at_playhead(input.seat, sink)?,
            KeyCode::Character(key) if key.eq_ignore_ascii_case("i") => {
                self.insert_at_playhead(input.seat, sink)?
            }
            KeyCode::Arrow(NavDirection::Left | NavDirection::Right) => {
                let frames = if input.modifiers.shift { 10.0 } else { 1.0 };
                let direction = if *input.key == KeyCode::Arrow(NavDirection::Left) {
                    -1.0
                } else {
                    1.0
                };
                let time = self.stepped_time(direction * frames);
                return Ok(self.seek_outcome(time));
            }
            KeyCode::Home | KeyCode::End => {
                let time = self
                    .navigation_extent(input.pane, input.bounds)
                    .map(|range| {
                        if *input.key == KeyCode::Home {
                            range.start()
                        } else {
                            range.end()
                        }
                    });
                return Ok(time.map_or(Outcome::Handled, |time| self.seek_outcome(time)));
            }
            KeyCode::Character(key) if key.eq_ignore_ascii_case("f") => {
                return Ok(if self.frame_keys(input.pane, input.bounds) {
                    Outcome::Framed
                } else {
                    Outcome::Handled
                });
            }
            _ => return Ok(Outcome::Ignored),
        };
        Ok(receipt.map_or(Outcome::Handled, Outcome::Committed))
    }

    pub fn clipboard(&self) -> &TimelineClipboard {
        &self.clipboard
    }

    pub fn set_clipboard(&mut self, clipboard: TimelineClipboard) {
        self.clipboard = clipboard;
    }

    /// Copies visible selected keys, including keys from locked tracks.
    pub fn copy_selected_keys(&mut self) -> Result<usize, TimelineError> {
        let mut keys: Vec<_> = self
            .selection
            .iter()
            .filter_map(|&id| self.visible_key(id))
            .collect();
        keys.sort_unstable_by_key(|key| (key.track, key.index));
        if keys.is_empty() {
            return Ok(0);
        }
        self.clipboard = self.copy_payload(&keys)?;
        Ok(keys.len())
    }

    /// Inserts a sampled curve value or an event with the track's label on each selected
    /// editable track. Selected keys also identify their tracks.
    pub fn insert_at_playhead<S: TransactionSink<TimelineTransaction>>(
        &mut self,
        seat: SeatId,
        sink: &mut S,
    ) -> Result<Option<S::Receipt>, TimelineCommandError<S::Rejection>> {
        self.ensure_idle()?;
        let mut tracks: Vec<_> = self
            .selection
            .iter()
            .filter_map(|id| self.editable_track(id.track()))
            .collect();
        tracks.sort_unstable();
        tracks.dedup();
        let time = self.playhead;
        let drafts = tracks
            .into_iter()
            .filter_map(|track| {
                let value = self.snapshot.tracks[track].insertion_value(time)?;
                Some(Insertion { track, time, value })
            })
            .collect();
        self.insert_batch(seat, TimelineEdit::InsertKeys, drafts, sink)
    }

    pub fn delete_selected_keys<S: TransactionSink<TimelineTransaction>>(
        &mut self,
        sink: &mut S,
    ) -> Result<Option<S::Receipt>, TimelineCommandError<S::Rejection>> {
        self.ensure_idle()?;
        let mut keys: Vec<_> = self
            .selection
            .iter()
            .filter_map(|&id| {
                if let TimelineSelectId::Key(track, key) = id {
                    self.editable_track(track).map(|index| (index, key))
                } else {
                    None
                }
            })
            .collect();
        if keys.is_empty() {
            return Ok(None);
        }
        keys.sort_unstable_by_key(|&(track, _)| track);
        let id = self.begin_structural(
            SeatId::PRIMARY,
            TimelineEdit::DeleteKeys,
            keys.iter().map(|&(track, _)| track),
        );
        for batch in keys.chunk_by(|a, b| a.0 == b.0) {
            let ids: FxHashSet<KeyId> = batch.iter().map(|&(_, key)| key).collect();
            self.snapshot.tracks[batch[0].0].delete_keys(&ids);
        }
        self.finish_structural(id, sink)
    }

    /// Duplicates at the playhead. If it is already at the selection start, the copy begins
    /// one frame after the selection end. The clipboard is left available for future pastes.
    pub fn duplicate_selected_keys<S: TransactionSink<TimelineTransaction>>(
        &mut self,
        seat: SeatId,
        sink: &mut S,
    ) -> Result<Option<S::Receipt>, TimelineCommandError<S::Rejection>> {
        self.ensure_idle()?;
        let keys = self.selected_keys();
        let Some(range) = key_extent(keys.iter().copied()) else {
            return Ok(None);
        };
        let time = if self.playhead == range.start() {
            (range.end() + self.frame_rate.fps().recip()).max(range.end().next_up())
        } else {
            self.playhead
        };
        let payload = self.copy_payload(&keys)?;
        let drafts = self.clipboard_drafts(&payload, time)?;
        self.insert_batch(seat, TimelineEdit::DuplicateKeys, drafts, sink)
    }

    /// Pastes into the payload's stable track IDs with its first key at the current playhead.
    /// Any invalid destination or curve time rejects the whole batch.
    pub fn paste_keys<S: TransactionSink<TimelineTransaction>>(
        &mut self,
        seat: SeatId,
        sink: &mut S,
    ) -> Result<Option<S::Receipt>, TimelineCommandError<S::Rejection>> {
        self.ensure_idle()?;
        let drafts = self.clipboard_drafts(&self.clipboard, self.playhead)?;
        self.insert_batch(seat, TimelineEdit::InsertKeys, drafts, sink)
    }

    fn editable_track(&self, track: TrackId) -> Option<usize> {
        let index = self.snapshot.index(track)?;
        let track = &self.snapshot.tracks[index];
        (self.snapshot.is_expanded(index) && !track.locked && !track.is_group()).then_some(index)
    }

    fn copy_payload(&self, keys: &[DragKey]) -> Result<TimelineClipboard, TimelineError> {
        let first = key_extent(keys.iter().copied())
            .ok_or(TimelineError::InvalidPosition)?
            .start();
        Ok(TimelineClipboard {
            keys: keys
                .iter()
                .map(|key| {
                    let track = &self.snapshot.tracks[key.track];
                    ClipboardKey {
                        track: track.id,
                        time_offset: key.before[0] - first,
                        value: track.key_value_at(key.index).expect("resolved key index"),
                    }
                })
                .collect(),
        })
    }

    fn clipboard_drafts(
        &self,
        payload: &TimelineClipboard,
        origin: f64,
    ) -> Result<Vec<Insertion>, TimelineError> {
        payload
            .keys()
            .iter()
            .map(|key| {
                let time = origin + key.time_offset;
                if !time.is_finite() {
                    return Err(TimelineError::InvalidPosition);
                }
                Ok(Insertion {
                    track: self
                        .editable_track(key.track)
                        .ok_or(TimelineError::Uneditable)?,
                    time,
                    value: key.value.clone(),
                })
            })
            .collect()
    }

    fn insert_batch<S: TransactionSink<TimelineTransaction>>(
        &mut self,
        seat: SeatId,
        edit: TimelineEdit,
        mut drafts: Vec<Insertion>,
        sink: &mut S,
    ) -> Result<Option<S::Receipt>, TimelineCommandError<S::Rejection>> {
        if drafts.is_empty() {
            return Ok(None);
        }
        drafts.sort_by_key(|draft| draft.track);
        let id = self.begin_structural(seat, edit, drafts.iter().map(|draft| draft.track));
        let mut inserted = Vec::with_capacity(drafts.len());
        for batch in drafts.chunk_by(|a, b| a.track == b.track) {
            let positions = batch.iter().map(|key| (key.time, &key.value));
            if let Err(error) =
                self.snapshot.tracks[batch[0].track].insert_keys(positions, &mut inserted)
            {
                self.cancel(id);
                return Err(error.into());
            }
        }
        let receipt = self.finish_structural(id, sink)?;
        if receipt.is_some() {
            self.clear_selection();
            if let Some((first, rest)) = inserted.split_first() {
                self.select_live(seat, *first, SelectionOp::Replace);
                for target in rest {
                    self.selection.add(
                        target,
                        &SelectionTarget(*target),
                        &mut self.selection_delta,
                    );
                }
            }
        }
        Ok(receipt)
    }

    fn begin_structural(
        &mut self,
        seat: SeatId,
        edit: TimelineEdit,
        indices: impl Iterator<Item = usize>,
    ) -> TransactionId {
        let tracks = self.capture_tracks(indices);
        self.begin(
            seat,
            Gesture::Edit {
                kind: EditKind::Structural(edit),
                tracks,
            },
        )
    }

    fn finish_structural<S: TransactionSink<TimelineTransaction>>(
        &mut self,
        id: TransactionId,
        sink: &mut S,
    ) -> Result<Option<S::Receipt>, TimelineCommandError<S::Rejection>> {
        self.session.update_live(id, ());
        self.commit_edit(id, sink)
            .map_err(TimelineCommandError::Rejected)
    }

    fn stepped_time(&self, frames: f64) -> f64 {
        let fps = self.frame_rate.fps();
        let frame = self.playhead * fps;
        let nearest = frame.round();
        let tolerance = (4.0 * f64::EPSILON * frame.abs()).min(0.25);
        let anchor = if (frame - nearest).abs() <= tolerance {
            nearest
        } else if frames < 0.0 {
            frame.ceil()
        } else {
            frame.floor()
        };
        (anchor + frames) / fps
    }

    fn seek_outcome<Receipt>(&mut self, time: f64) -> TimelineKeyOutcome<Receipt> {
        if self.set_playhead(time) {
            TimelineKeyOutcome::Playhead(self.playhead)
        } else {
            TimelineKeyOutcome::Handled
        }
    }

    fn navigation_extent(&self, pane: TimelinePane, bounds: Rect) -> Option<TimeRange> {
        let selected = key_extent(self.selection.iter().filter_map(|&id| {
            if pane == TimelinePane::CurveEditor
                && !matches!(id, TimelineSelectId::Key(_, KeyId::Curve(_)))
            {
                return None;
            }
            self.visible_key(id)
        }));
        selected.or_else(|| match pane {
            TimelinePane::DopeSheet => track_extent(
                self.snapshot
                    .rows
                    .iter()
                    .map(|&index| &self.snapshot.tracks[index]),
            ),
            TimelinePane::CurveEditor => track_extent(
                self.curve_editor(bounds, self.curve_row_height(bounds))
                    .tracks(),
            ),
        })
    }

    fn frame_keys(&mut self, pane: TimelinePane, bounds: Rect) -> bool {
        let Some(time) = self.navigation_extent(pane, bounds) else {
            return false;
        };
        let padding = (f64::from(bounds.width) * 0.1).min(24.0);
        let screen = (f64::from(bounds.x) + padding)..(right(bounds) - padding);
        let mut time_axis = self.time_axis;
        let mut value_axis = self.value_axis;
        if !time_axis.fit(time, screen) {
            return false;
        }
        if pane == TimelinePane::CurveEditor
            && let Some([min, max]) = self.navigation_values(bounds)
        {
            let padding = (f64::from(bounds.height) * 0.1).min(24.0);
            if !value_axis.fit_values(bounds, min, max, padding) {
                return false;
            }
        }
        (self.time_axis, self.value_axis) = (time_axis, value_axis);
        true
    }

    fn navigation_values(&self, bounds: Rect) -> Option<[f64; 2]> {
        let selected = self.selection.iter().filter_map(|&id| match id {
            TimelineSelectId::Key(_, KeyId::Curve(_)) => Some(self.visible_key(id)?.before[1]),
            _ => None,
        });
        value_extent(selected).or_else(|| {
            let editor = self.curve_editor(bounds, self.curve_row_height(bounds));
            value_extent(editor.tracks().flat_map(|track| {
                track
                    .curve()
                    .into_iter()
                    .flat_map(|curve| curve.keys())
                    .map(|key| f64::from(key.position[1]))
            }))
        })
    }
}

fn track_extent<'a>(tracks: impl Iterator<Item = &'a TimelineTrack>) -> Option<TimeRange> {
    let (start, end) = tracks
        .filter_map(TimelineTrack::key_time_range)
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(start, end), range| {
            (start.min(range.start()), end.max(range.end()))
        });
    TimeRange::new(start, end)
}

fn value_extent(values: impl Iterator<Item = f64>) -> Option<[f64; 2]> {
    let [min, max] = values.fold([f64::INFINITY, f64::NEG_INFINITY], |[min, max], value| {
        [min.min(value), max.max(value)]
    });
    (min <= max).then_some([min, max])
}
