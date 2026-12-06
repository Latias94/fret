//! Atomic proposals for host-owned document and Undo history.

use fret_canvas::{CurveKeyId, CurveTransaction, EditTransaction};
use fret_core::TransactionId;
use rustc_hash::FxHashSet;
use smallvec::SmallVec;

use crate::{
    EventKey, TimelineError, TimelineSnapshot, TrackId,
    model::{TrackContent, TrackState},
};

#[derive(Debug, Clone, PartialEq)]
pub struct TimelineTransaction {
    pub id: TransactionId,
    changes: SmallVec<[TimelineChange; 2]>,
}

impl TimelineTransaction {
    pub(crate) fn new(id: TransactionId, changes: SmallVec<[TimelineChange; 2]>) -> Self {
        Self { id, changes }
    }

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
    /// Applies a proposal or its inverse. A matching result is safe to replay. Any conflicting
    /// track rejects the whole batch before any track is changed.
    pub fn apply_transaction(
        &mut self,
        transaction: &TimelineTransaction,
        direction: TimelineDirection,
    ) -> Result<(), TimelineError> {
        let mut pending = SmallVec::<[_; 2]>::new();
        // Require the document to be wholly at the expected baseline or wholly at the result.
        let mut applied = None;
        for change in transaction.changes() {
            let track = change.track();
            let index = self.index(track).ok_or(TimelineError::Conflict(track))?;
            let (before, after) = match (&self.tracks[index].content, change) {
                (TrackContent::Curve(track), TimelineChange::Curve { edit, held, .. }) => {
                    let snapshot = track.curve.snapshot();
                    let (before_curve, after_curve) = direction.states(edit);
                    let (before_held, after_held) = direction.states(held);
                    (
                        snapshot == *before_curve && &track.held == before_held,
                        snapshot == *after_curve && &track.held == after_held,
                    )
                }
                (TrackContent::Events(keys), TimelineChange::Events { edit, .. }) => {
                    let (before, after) = direction.states(edit);
                    (keys == before, keys == after)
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
                (TrackContent::Events(keys), TimelineChange::Events { edit, .. }) => {
                    keys.clone_from(direction.states(edit).1);
                }
                _ => unreachable!("validated track change"),
            }
        }
        Ok(())
    }
}
