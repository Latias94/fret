//! Atomic proposals for host-owned document and Undo history.

use fret_canvas::{CurveKeyId, CurveTransaction, EditTransaction};
use fret_core::TransactionId;
use rustc_hash::FxHashSet;
use smallvec::SmallVec;
use thiserror::Error;

use crate::{
    EventKey, LoopRegion, MarkerId, TimelineError, TimelineMarker, TimelineSnapshot, TrackId,
    model::{TrackContent, TrackState},
};

#[derive(Debug, Clone, PartialEq)]
pub enum TimelineEdit {
    MoveKeys,
    ScaleKeys,
    EditTangent,
    /// Includes pasting from the clipboard.
    InsertKeys,
    DeleteKeys,
    DuplicateKeys,
    EditLoop(EditTransaction<Option<LoopRegion>>),
    EditMarker {
        id: MarkerId,
        change: EditTransaction<Option<TimelineMarker>>,
    },
}

impl TimelineEdit {
    pub(crate) fn changes_key_membership(&self) -> bool {
        matches!(
            self,
            Self::InsertKeys | Self::DeleteKeys | Self::DuplicateKeys
        )
    }
}

#[derive(Debug, PartialEq, Eq, Error)]
pub enum TimelineCommandError<Rejection> {
    #[error(transparent)]
    Invalid(#[from] TimelineError),
    #[error("the host rejected the timeline edit")]
    Rejected(Rejection),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TimelineTransaction {
    pub id: TransactionId,
    edit: TimelineEdit,
    changes: SmallVec<[TimelineChange; 2]>,
}

impl TimelineTransaction {
    pub(crate) fn new(
        id: TransactionId,
        edit: TimelineEdit,
        changes: SmallVec<[TimelineChange; 2]>,
    ) -> Self {
        Self { id, edit, changes }
    }

    pub fn edit(&self) -> &TimelineEdit {
        &self.edit
    }

    /// The per-track before and after data for a key edit.
    pub fn changes(&self) -> &[TimelineChange] {
        &self.changes
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TimelineChange {
    Curve {
        track: TrackId,
        edit: CurveTransaction,
        held: EditTransaction<FxHashSet<CurveKeyId>>,
    },
    Events {
        track: TrackId,
        edit: EditTransaction<Vec<EventKey>>,
    },
}

impl TimelineChange {
    pub fn track(&self) -> TrackId {
        match self {
            Self::Curve { track, .. } | Self::Events { track, .. } => *track,
        }
    }

    pub(crate) fn between(track: TrackId, before: &TrackState, after: TrackState) -> Option<Self> {
        if before == &after {
            return None;
        }
        match (before, after) {
            (
                TrackState::Curve {
                    curve: before,
                    held: before_held,
                },
                TrackState::Curve {
                    curve: after,
                    held: after_held,
                },
            ) => Some(Self::Curve {
                track,
                edit: CurveTransaction {
                    before: before.clone(),
                    after,
                },
                held: EditTransaction {
                    before: before_held.clone(),
                    after: after_held,
                },
            }),
            (TrackState::Events(before), TrackState::Events(after)) => Some(Self::Events {
                track,
                edit: EditTransaction {
                    before: before.clone(),
                    after,
                },
            }),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimelineDirection {
    Forward,
    Reverse,
}

impl TimelineDirection {
    fn states<T>(self, edit: &EditTransaction<T>) -> (&T, &T) {
        match self {
            Self::Forward => (&edit.before, &edit.after),
            Self::Reverse => (&edit.after, &edit.before),
        }
    }
}

impl TimelineSnapshot {
    /// Applies a proposal after checking authoritative track locks. Any locked or conflicting
    /// track rejects the whole batch before any track is changed.
    pub fn apply_transaction(
        &mut self,
        transaction: &TimelineTransaction,
        direction: TimelineDirection,
    ) -> Result<(), TimelineError> {
        self.apply_transaction_inner(
            transaction,
            direction,
            direction == TimelineDirection::Forward,
        )
    }

    /// Replays an accepted history entry for Undo or Redo, independent of current track locks.
    pub fn replay_transaction(
        &mut self,
        transaction: &TimelineTransaction,
        direction: TimelineDirection,
    ) -> Result<(), TimelineError> {
        self.apply_transaction_inner(transaction, direction, false)
    }

    fn apply_transaction_inner(
        &mut self,
        transaction: &TimelineTransaction,
        direction: TimelineDirection,
        require_editable: bool,
    ) -> Result<(), TimelineError> {
        match transaction.edit() {
            TimelineEdit::EditLoop(edit) => {
                let (before, after) = direction.states(edit);
                if &self.loop_region != before && &self.loop_region != after {
                    return Err(TimelineError::LoopConflict);
                }
                self.loop_region = *after;
                return Ok(());
            }
            TimelineEdit::EditMarker { id, change } => {
                let (before, after) = direction.states(change);
                let current = self.marker(*id);
                if current == after.as_ref() {
                    return Ok(());
                }
                if current != before.as_ref() {
                    return Err(TimelineError::MarkerConflict(*id));
                }
                self.markers.set(*id, after.clone());
                return Ok(());
            }
            _ => {}
        }
        let mut pending = SmallVec::<[_; 2]>::new();
        // Require the document to be wholly at the expected baseline or wholly at the result.
        let mut applied = None;
        for change in transaction.changes() {
            let track = change.track();
            let index = self.index(track).ok_or(TimelineError::Conflict(track))?;
            if require_editable && self.tracks[index].locked {
                return Err(TimelineError::Uneditable);
            }
            let (before, after) = match (&self.tracks[index].content, change) {
                (TrackContent::Curve(track), TimelineChange::Curve { edit, held, .. }) => {
                    let (before_curve, after_curve) = direction.states(edit);
                    let (before_held, after_held) = direction.states(held);
                    (
                        &track.held == before_held && track.curve.matches_snapshot(before_curve),
                        &track.held == after_held && track.curve.matches_snapshot(after_curve),
                    )
                }
                (TrackContent::Events(events), TimelineChange::Events { edit, .. }) => {
                    let (before, after) = direction.states(edit);
                    (&events.keys == before, &events.keys == after)
                }
                _ => (false, false),
            };
            if !(before || after) || applied.is_some_and(|applied| applied != after) {
                return Err(TimelineError::Conflict(track));
            }
            applied = Some(after);
            if before {
                pending.push((index, change));
            }
        }
        for (index, change) in pending {
            match (&mut self.tracks[index].content, change) {
                (TrackContent::Curve(track), TimelineChange::Curve { edit, held, .. }) => {
                    track.curve.restore(direction.states(edit).1);
                    track.held.clone_from(direction.states(held).1);
                }
                (TrackContent::Events(events), TimelineChange::Events { edit, .. }) => {
                    events.restore(direction.states(edit).1);
                }
                _ => unreachable!("validated track change"),
            }
        }
        Ok(())
    }
}
