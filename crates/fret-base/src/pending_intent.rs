use fret_core::{NodeId, OccupantId, SeatId, SeatStamp, UiTree};

use crate::EditKey;

/// Tracks a pending controlled-attribute receipt or deferred continuation together with its
/// originating surface, target occupant, and seat generation stamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PendingIntent<T, K = EditKey> {
    pub(crate) key: K,
    pub(crate) surface: OccupantId,
    pub(crate) target: OccupantId,
    pub(crate) seat: SeatStamp,
    pub(crate) payload: T,
}

#[allow(dead_code)]
impl<T, K> PendingIntent<T, K> {
    pub(crate) fn new(
        tree: &UiTree,
        key: K,
        surface: NodeId,
        target: NodeId,
        seat: SeatId,
        payload: T,
    ) -> Option<Self> {
        Some(Self {
            key,
            surface: tree.occupant_id(surface)?,
            target: tree.occupant_id(target)?,
            seat: tree.seat_stamp(seat),
            payload,
        })
    }

    pub(crate) fn from_occupants(
        key: K,
        surface: OccupantId,
        target: OccupantId,
        seat: SeatStamp,
        payload: T,
    ) -> Self {
        Self {
            key,
            surface,
            target,
            seat,
            payload,
        }
    }

    pub(crate) fn seat(&self) -> SeatId {
        self.seat.seat
    }

    pub(crate) fn is_live(&self, tree: &UiTree) -> bool {
        self.surface.is_live_in(tree)
            && self.target.is_live_in(tree)
            && tree.is_seat_stamp_live(self.seat)
    }

    pub(crate) fn is_on_surface(&self, surface: NodeId) -> bool {
        self.surface.node == surface
    }

    pub(crate) fn matches_key(&self, key: &K) -> bool
    where
        K: PartialEq,
    {
        self.key == *key
    }
}

/// Single-slot container for a pending controlled intent with supersede, key matching,
/// and staleness pruning helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PendingIntentSlot<T, K = EditKey> {
    inner: Option<PendingIntent<T, K>>,
}

impl<T, K> Default for PendingIntentSlot<T, K> {
    fn default() -> Self {
        Self { inner: None }
    }
}

#[allow(dead_code)]
impl<T, K> PendingIntentSlot<T, K> {
    pub(crate) fn is_some(&self) -> bool {
        self.inner.is_some()
    }

    pub(crate) fn is_none(&self) -> bool {
        self.inner.is_none()
    }

    pub(crate) fn get(&self) -> Option<&PendingIntent<T, K>> {
        self.inner.as_ref()
    }

    pub(crate) fn get_mut(&mut self) -> Option<&mut PendingIntent<T, K>> {
        self.inner.as_mut()
    }

    pub(crate) fn replace(&mut self, intent: PendingIntent<T, K>) -> Option<PendingIntent<T, K>> {
        self.inner.replace(intent)
    }

    pub(crate) fn set(&mut self, intent: Option<PendingIntent<T, K>>) {
        self.inner = intent;
    }

    pub(crate) fn take(&mut self) -> Option<PendingIntent<T, K>> {
        self.inner.take()
    }

    pub(crate) fn take_matching(&mut self, key: &K) -> Option<PendingIntent<T, K>>
    where
        K: PartialEq,
    {
        self.inner.take_if(|pending| pending.key == *key)
    }

    pub(crate) fn take_if(
        &mut self,
        predicate: impl FnOnce(&PendingIntent<T, K>) -> bool,
    ) -> Option<PendingIntent<T, K>> {
        self.inner.take_if(|pending| predicate(pending))
    }

    pub(crate) fn clear(&mut self) {
        self.inner = None;
    }

    pub(crate) fn prune_stale(&mut self, tree: &UiTree) -> Option<PendingIntent<T, K>> {
        self.inner.take_if(|pending| !pending.is_live(tree))
    }

    pub(crate) fn clear_surface(&mut self, surface: NodeId) -> Option<PendingIntent<T, K>> {
        self.inner.take_if(|pending| pending.is_on_surface(surface))
    }

    pub(crate) fn clear_seat(&mut self, seat: SeatId) -> Option<PendingIntent<T, K>> {
        self.inner.take_if(|pending| pending.seat() == seat)
    }
}
