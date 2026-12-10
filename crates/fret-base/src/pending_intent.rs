use fret_core::{
    ChangeSource, NodeId, OccupantId, SeatId, SeatStamp, UiTree, behaviors::Interaction,
};
use smallvec::SmallVec;

use crate::{EditKey, EditOrigin, RowKey};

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
}

#[derive(Debug, Default)]
pub(crate) struct DeferredActivations(SmallVec<[PendingIntent<FocusedItem>; 2]>);

#[derive(Debug)]
struct FocusedItem {
    source: ChangeSource,
    row_key: RowKey,
    focus_revision: u64,
}

impl DeferredActivations {
    pub(crate) fn queue(
        &mut self,
        tree: &UiTree,
        key: EditKey,
        origin: EditOrigin,
        row_key: RowKey,
    ) {
        let Some(intent) = PendingIntent::new(
            tree,
            key,
            origin.surface,
            origin.target,
            origin.seat,
            FocusedItem {
                source: origin.source,
                row_key,
                focus_revision: tree.focus_revision_for_seat(origin.seat),
            },
        ) else {
            return;
        };
        self.0
            .retain(|previous| previous.seat() != origin.seat && previous.is_live(tree));
        self.0.push(intent);
    }

    pub(crate) fn settle(
        &mut self,
        tree: &UiTree,
        key: EditKey,
        eligible: impl Fn(NodeId, &RowKey) -> bool,
    ) -> Option<EditOrigin> {
        let next = self
            .0
            .iter()
            .rfind(|intent| {
                let seat = intent.seat();
                let target = intent.target.node;
                intent.matches_key(&key)
                    && intent.is_live(tree)
                    && tree.focus_revision_for_seat(seat) == intent.payload.focus_revision
                    && tree.focused_for_seat(seat) == Some(target)
                    && eligible(target, &intent.payload.row_key)
                    && tree.can_interact_for_seat(
                        intent.surface.node,
                        seat,
                        target,
                        Interaction::Edit,
                    )
            })
            .map(|intent| EditOrigin {
                target: intent.target.node,
                surface: intent.surface.node,
                seat: intent.seat(),
                source: intent.payload.source,
            });
        self.0.retain(|intent| !intent.matches_key(&key));
        next
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }
}
