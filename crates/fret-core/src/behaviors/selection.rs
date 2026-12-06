//! Shared selection and navigation contracts for keyed collections.

use std::marker::PhantomData;

use bitflags::bitflags;

use crate::NavDirection;

bitflags! {
    /// Live eligibility shared by pointer, keyboard, range, and accessibility selection.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct ItemEligibility: u8 {
        const EXISTS     = 1 << 0;
        const VISIBLE    = 1 << 1;
        const FOCUSABLE  = 1 << 2;
        const SELECTABLE = 1 << 3;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatSelectionCursor<K> {
    pub anchor: Option<K>,
    pub range_head: Option<K>,
}

impl<K> Default for SeatSelectionCursor<K> {
    fn default() -> Self {
        Self {
            anchor: None,
            range_head: None,
        }
    }
}

/// Keys whose selection membership changed in one operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectionDelta<K> {
    pub added: Vec<K>,
    pub removed: Vec<K>,
}

impl<K> Default for SelectionDelta<K> {
    fn default() -> Self {
        Self {
            added: Vec::new(),
            removed: Vec::new(),
        }
    }
}

/// A borrowed view of the current collection, including keys without realized nodes.
pub trait CollectionTopology<K> {
    fn eligibility(&self, key: &K) -> ItemEligibility;
    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a K>
    where
        K: 'a;
}

/// Chooses a key with the statically dispatched navigation policy of a collection.
pub trait NavDelegate<K> {
    type Topology: CollectionTopology<K> + ?Sized;

    fn navigate<'a>(
        &self,
        topology: &'a Self::Topology,
        from: Option<&K>,
        direction: NavDirection,
    ) -> Option<&'a K>;
}

/// Selection membership and per-seat cursors for one keyed collection.
#[derive(Debug)]
pub struct SelectionCore<K> {
    _key: PhantomData<K>,
}

impl<K> Default for SelectionCore<K> {
    fn default() -> Self {
        Self { _key: PhantomData }
    }
}
