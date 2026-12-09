//! Shared selection and navigation contracts for keyed collections.

use std::{borrow::Borrow, cmp::Ordering, hash::Hash, marker::PhantomData};

use bitflags::bitflags;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use super::{SelectionMode, SelectionOp};
use crate::{KeyCode, Modifiers, NavDirection, SeatId, semantics::Orientation};

bitflags! {
    /// Live eligibility shared by pointer, keyboard, range, and accessibility selection.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
    pub struct ItemEligibility: u8 {
        /// Key identifies an item in the current collection.
        const EXISTS     = 1 << 0;
        /// Item participates in the collection's current visible order.
        const VISIBLE    = 1 << 1;
        /// Item accepts navigation focus when it exists and is visible.
        const FOCUSABLE  = 1 << 2;
        /// Item accepts selection when it exists and is visible.
        const SELECTABLE = 1 << 3;
    }
}

impl ItemEligibility {
    /// Requires an existing, visible key with selection permission.
    pub fn is_selectable(self) -> bool {
        self.contains(Self::EXISTS | Self::VISIBLE | Self::SELECTABLE)
    }

    /// Requires an existing, visible key with navigation focus permission.
    pub fn is_focusable(self) -> bool {
        self.contains(Self::EXISTS | Self::VISIBLE | Self::FOCUSABLE)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Seat-local endpoints for extending selection across a keyed collection.
pub struct SeatSelectionCursor<K> {
    /// Starting key retained across successive range operations.
    pub anchor: Option<K>,
    /// Current end of the most recent range operation.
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
    /// Keys that joined the selection in this update.
    pub added: Vec<K>,
    /// Keys that left the selection in this update.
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

impl<K> SelectionDelta<K> {
    /// Reports whether selection membership changed.
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }

    /// Resets the delta while retaining both output buffers.
    pub fn clear(&mut self) {
        self.added.clear();
        self.removed.clear();
    }
}

/// A borrowed view of the current collection, including keys without realized nodes.
pub trait CollectionTopology<K> {
    /// Reports the current presence, exposure, and selection or focus permissions for a key.
    fn eligibility(&self, key: &K) -> ItemEligibility;

    /// Yields unique keys in presentation order, including every selectable or focusable key.
    fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a K>
    where
        K: 'a;

    /// Finds the key's zero-based presentation index, if present.
    fn presentation_index(&self, key: &K) -> Option<usize>
    where
        K: Eq,
    {
        self.presentation_order()
            .position(|candidate| candidate == key)
    }

    /// Yields the inclusive range between endpoints. A cell topology can override this
    /// with a rectangle. Selection applies live eligibility to every returned key.
    fn range<'a>(&'a self, anchor: &K, head: &K) -> impl Iterator<Item = &'a K>
    where
        K: Eq + 'a,
    {
        let (start, len) = self
            .presentation_index(anchor)
            .zip(self.presentation_index(head))
            .map_or((0, 0), |(a, b)| (a.min(b), a.abs_diff(b) + 1));
        self.presentation_order().skip(start).take(len)
    }
}

/// Chooses a key with the statically dispatched navigation policy of a collection.
pub trait NavDelegate<K> {
    /// Topology that supplies candidate keys and eligibility for this delegate.
    type Topology: CollectionTopology<K> + ?Sized;

    /// Resolves a directional step from the given key, or enters the collection when absent.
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
    mode: SelectionMode,
    selected: FxHashSet<K>,
    cursors: FxHashMap<SeatId, SeatSelectionCursor<K>>,
    scratch: FxHashSet<K>,
    // A selected key with claims here is temporary. Entries exist only for keys
    // supplied by a range gesture, so baseline selection needs no snapshot.
    contributions: RangeContributions<K>,
}

type RangeClaims = SmallVec<[RangeClaim; 2]>;

#[derive(Debug)]
struct RangeClaim {
    seat: SeatId,
    seen: bool,
}

/// Reuses overflow buffers when overlapping gestures repeatedly enter and leave a key.
#[derive(Debug)]
struct RangeContributions<K> {
    by_key: FxHashMap<K, RangeClaims>,
    spare: Vec<RangeClaims>,
}

impl<K: Eq + Hash + Clone> RangeContributions<K> {
    fn mark(&mut self, key: &K, seat: SeatId) -> bool {
        let Some(claims) = self.by_key.get_mut(key) else {
            return false;
        };
        if let Some(claim) = claims.iter_mut().find(|claim| claim.seat == seat) {
            claim.seen = true;
        } else {
            claims.push(RangeClaim { seat, seen: true });
        }
        true
    }

    fn insert(&mut self, key: &K, seat: SeatId, seen: bool) {
        let mut claims = self.spare.pop().unwrap_or_default();
        claims.push(RangeClaim { seat, seen });
        self.by_key.insert(key.clone(), claims);
    }

    fn remove(&mut self, key: &K) {
        if let Some(claims) = self.by_key.remove(key) {
            recycle_claims(&mut self.spare, claims);
        }
    }

    fn retain(&mut self, mut keep: impl FnMut(&K, &mut RangeClaims) -> bool) {
        self.by_key.retain(|key, claims| {
            if keep(key, claims) {
                true
            } else {
                recycle_claims(&mut self.spare, std::mem::take(claims));
                false
            }
        });
    }

    fn clear(&mut self) {
        self.retain(|_, _| false);
    }
}

fn recycle_claims(spare: &mut Vec<RangeClaims>, mut claims: RangeClaims) {
    if claims.spilled() {
        claims.clear();
        spare.push(claims);
    }
}

impl<K> Default for SelectionCore<K> {
    fn default() -> Self {
        Self::new(SelectionMode::default())
    }
}

impl<K> SelectionCore<K> {
    /// Starts an empty selection with the specified cardinality policy.
    pub fn new(mode: SelectionMode) -> Self {
        Self {
            mode,
            selected: FxHashSet::default(),
            cursors: FxHashMap::default(),
            scratch: FxHashSet::default(),
            contributions: RangeContributions {
                by_key: FxHashMap::default(),
                spare: Vec::new(),
            },
        }
    }

    /// Returns the configured cardinality policy.
    pub fn mode(&self) -> SelectionMode {
        self.mode
    }

    /// Iterates selected keys in unspecified order.
    pub fn iter(&self) -> impl Iterator<Item = &K> {
        self.selected.iter()
    }

    /// Counts selected keys, including keys without a realized node.
    pub fn len(&self) -> usize {
        self.selected.len()
    }

    /// Reports whether any key is currently selected.
    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    /// Borrows the seat's current endpoints, when present.
    pub fn cursor(&self, seat: SeatId) -> Option<&SeatSelectionCursor<K>> {
        self.cursors.get(&seat)
    }

    /// Installs a controller- or host-accepted cursor. An empty cursor releases the seat.
    pub fn set_cursor(&mut self, seat: SeatId, cursor: SeatSelectionCursor<K>) {
        if cursor.anchor.is_none() && cursor.range_head.is_none() {
            self.cursors.remove(&seat);
        } else {
            self.cursors.insert(seat, cursor);
        }
    }
}

impl<K: Eq + Hash + Clone> SelectionCore<K> {
    /// Tests membership using a borrowed form of the key.
    pub fn contains<Q: Eq + Hash + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.selected.contains(key)
    }

    /// Applies pointer selection modifiers. Shift takes precedence over Ctrl or Meta.
    pub fn select_with_modifiers(
        &mut self,
        seat: SeatId,
        key: &K,
        modifiers: Modifiers,
        topology: &(impl CollectionTopology<K> + ?Sized),
        delta: &mut SelectionDelta<K>,
    ) {
        let op = if modifiers.shift {
            SelectionOp::Extend
        } else if modifiers.ctrl || modifiers.meta {
            SelectionOp::Toggle
        } else {
            SelectionOp::Replace
        };
        self.select(seat, key, op, topology, delta);
    }

    /// Applies a selection operation and overwrites `delta` with membership changes.
    /// Plain Shift replaces shared membership with the range from this seat's anchor.
    /// In single-selection mode all three operations select just the addressed item.
    pub fn select(
        &mut self,
        seat: SeatId,
        key: &K,
        op: SelectionOp,
        topology: &(impl CollectionTopology<K> + ?Sized),
        delta: &mut SelectionDelta<K>,
    ) {
        delta.clear();
        if !topology.eligibility(key).is_selectable() {
            return;
        }
        let cursor = self.cursors.entry(seat).or_default();
        if self.mode == SelectionMode::Multiple {
            match op {
                SelectionOp::Toggle => {
                    self.contributions.remove(key);
                    if let Some(removed) = self.selected.take(key) {
                        delta.removed.push(removed);
                    } else {
                        insert_member(&mut self.selected, key, delta);
                    }
                    set_endpoint(&mut cursor.anchor, Some(key));
                    set_endpoint(&mut cursor.range_head, Some(key));
                    return;
                }
                SelectionOp::Extend => {
                    if let Some(anchor) = cursor.anchor.as_ref() {
                        let mut range = topology
                            .range(anchor, key)
                            .filter(|key| topology.eligibility(key).is_selectable())
                            .peekable();
                        if range.peek().is_some() {
                            self.contributions.clear();
                            replace_membership(&mut self.selected, &mut self.scratch, range, delta);
                            set_endpoint(&mut cursor.range_head, Some(key));
                            return;
                        }
                    }
                }
                SelectionOp::Replace => {}
            }
        }
        self.contributions.clear();
        replace_membership(&mut self.selected, &mut self.scratch, [key], delta);
        set_endpoint(&mut cursor.anchor, Some(key));
        set_endpoint(&mut cursor.range_head, Some(key));
    }

    /// Adds a live key, or replaces membership in single-selection mode.
    pub fn add(
        &mut self,
        key: &K,
        topology: &(impl CollectionTopology<K> + ?Sized),
        delta: &mut SelectionDelta<K>,
    ) {
        delta.clear();
        if !topology.eligibility(key).is_selectable() {
            return;
        }
        if self.mode == SelectionMode::Single {
            self.contributions.clear();
            replace_membership(&mut self.selected, &mut self.scratch, [key], delta);
        } else {
            self.contributions.remove(key);
            insert_member(&mut self.selected, key, delta);
        }
    }

    /// Removes a key and appends its membership change to `delta` if selected.
    pub fn remove(&mut self, key: &K, delta: &mut SelectionDelta<K>) {
        delta.clear();
        self.contributions.remove(key);
        delta.removed.extend(self.selected.take(key));
    }

    /// Clears selected keys and appends the removals to `delta`.
    pub fn clear(&mut self, delta: &mut SelectionDelta<K>) {
        delta.clear();
        self.cursors.clear();
        self.contributions.clear();
        delta.removed.extend(self.selected.drain());
    }

    /// Selects every currently selectable key. Single mode selects the first in presentation order.
    pub fn select_all(
        &mut self,
        topology: &(impl CollectionTopology<K> + ?Sized),
        delta: &mut SelectionDelta<K>,
    ) {
        delta.clear();
        self.contributions.clear();
        let limit = if self.mode == SelectionMode::Single {
            1
        } else {
            usize::MAX
        };
        let keys = topology
            .presentation_order()
            .filter(|key| topology.eligibility(key).is_selectable())
            .take(limit);
        replace_membership(&mut self.selected, &mut self.scratch, keys, delta);
    }

    /// Replaces this seat's additive marquee or range. Pre-gesture membership stays
    /// selected, as do temporary keys still covered by another seat. An empty range
    /// retracts this seat's contribution. In single mode an empty selection can preview
    /// the first eligible key while an existing permanent selection takes precedence.
    pub fn apply_range_contribution<'a>(
        &mut self,
        seat: SeatId,
        keys: impl IntoIterator<Item = &'a K>,
        topology: &(impl CollectionTopology<K> + ?Sized),
        delta: &mut SelectionDelta<K>,
    ) where
        K: 'a,
    {
        delta.clear();
        let mut keys = keys
            .into_iter()
            .filter(|key| topology.eligibility(key).is_selectable());
        if self.mode == SelectionMode::Single {
            let next = keys.next();
            if let Some(key) = next {
                self.contributions.mark(key, seat);
            }
            self.retract_unseen(seat, delta);
            if let Some(key) = next
                && self.selected.is_empty()
            {
                insert_member(&mut self.selected, key, delta);
                self.contributions.insert(key, seat, false);
            }
            return;
        }
        for key in keys {
            if !self.contributions.mark(key, seat) && insert_member(&mut self.selected, key, delta)
            {
                self.contributions.insert(key, seat, true);
            }
        }
        self.retract_unseen(seat, delta);
    }

    /// Makes this seat's current contribution permanent, without changing membership.
    pub fn finish_range_contribution(&mut self, seat: SeatId) {
        self.contributions
            .retain(|_, claims| !claims.iter().any(|claim| claim.seat == seat));
    }

    fn retract_unseen(&mut self, seat: SeatId, delta: &mut SelectionDelta<K>) {
        self.contributions.retain(|key, claims| {
            claims.retain_mut(|claim| claim.seat != seat || std::mem::take(&mut claim.seen));
            if claims.is_empty() {
                delta.removed.extend(self.selected.take(key));
                false
            } else {
                true
            }
        });
    }

    /// Proposes a new cursor without publishing it. Keep the proposal until the host
    /// approves it, then install it with [`Self::set_cursor`]. The old order locates
    /// a deleted endpoint. Ties favor the following neighbor.
    pub fn reanchor_with_topology(
        &self,
        seat: SeatId,
        previous: &(impl CollectionTopology<K> + ?Sized),
        current: &(impl CollectionTopology<K> + ?Sized),
    ) -> Option<SeatSelectionCursor<K>> {
        let cursor = self.cursors.get(&seat)?;
        let proposed = reanchor(cursor, previous, current)?;
        Some(SeatSelectionCursor {
            anchor: proposed.anchor.cloned(),
            range_head: proposed.range_head.cloned(),
        })
    }

    /// Removes missing keys and proposes new cursors for seats whose endpoints disappeared.
    /// Return true from `accept` to apply a proposed cursor. Hidden or disabled keys
    /// that still exist retain their selection until the next explicit selection operation.
    pub fn retain_with_topology(
        &mut self,
        previous: &(impl CollectionTopology<K> + ?Sized),
        current: &(impl CollectionTopology<K> + ?Sized),
        delta: &mut SelectionDelta<K>,
        mut accept: impl FnMut(SeatId, SeatSelectionCursor<&K>) -> bool,
    ) {
        delta.clear();
        let exists = |key: &K| current.eligibility(key).contains(ItemEligibility::EXISTS);
        self.selected.retain(|key| {
            if exists(key) {
                true
            } else {
                delta.removed.push(key.clone());
                false
            }
        });
        self.contributions.retain(|key, _| exists(key));
        self.cursors.retain(|&seat, cursor| {
            if let Some(proposed) = reanchor(cursor, previous, current) {
                let SeatSelectionCursor { anchor, range_head } = proposed;
                if accept(seat, proposed) {
                    let anchor = (cursor.anchor.as_ref() != anchor).then(|| anchor.cloned());
                    let range_head =
                        (cursor.range_head.as_ref() != range_head).then(|| range_head.cloned());
                    if let Some(anchor) = anchor {
                        cursor.anchor = anchor;
                    }
                    if let Some(range_head) = range_head {
                        cursor.range_head = range_head;
                    }
                }
            }
            cursor.anchor.is_some() || cursor.range_head.is_some()
        });
    }
}

fn set_endpoint<K: Eq + Clone>(slot: &mut Option<K>, key: Option<&K>) {
    if slot.as_ref() != key {
        *slot = key.cloned();
    }
}

fn insert_member<K: Eq + Hash + Clone>(
    selected: &mut FxHashSet<K>,
    key: &K,
    delta: &mut SelectionDelta<K>,
) -> bool {
    if selected.contains(key) {
        return false;
    }
    selected.insert(key.clone());
    delta.added.push(key.clone());
    true
}

fn replace_membership<'a, K: Eq + Hash + Clone + 'a>(
    selected: &mut FxHashSet<K>,
    scratch: &mut FxHashSet<K>,
    keys: impl IntoIterator<Item = &'a K>,
    delta: &mut SelectionDelta<K>,
) {
    std::mem::swap(selected, scratch);
    for key in keys {
        if let Some(existing) = scratch.take(key) {
            selected.insert(existing);
        } else {
            insert_member(selected, key, delta);
        }
    }
    delta.removed.extend(scratch.drain());
}

fn reanchor<'a, K: Eq>(
    cursor: &'a SeatSelectionCursor<K>,
    previous: &'a (impl CollectionTopology<K> + ?Sized),
    current: &'a (impl CollectionTopology<K> + ?Sized),
) -> Option<SeatSelectionCursor<&'a K>> {
    let resolve = |key: &'a K| {
        if current.eligibility(key).contains(ItemEligibility::EXISTS) {
            return Some(key);
        }
        let selectable = |key: &K| current.eligibility(key).is_selectable();
        previous
            .presentation_index(key)
            .and_then(|index| {
                previous
                    .presentation_order()
                    .enumerate()
                    .filter(|(_, key)| selectable(key))
                    .min_by_key(|(candidate, _)| (candidate.abs_diff(index), *candidate < index))
                    .map(|(_, key)| key)
            })
            .or_else(|| current.presentation_order().find(|key| selectable(key)))
    };
    let anchor = cursor.anchor.as_ref().and_then(resolve);
    let head = cursor.range_head.as_ref().and_then(resolve);
    (anchor != cursor.anchor.as_ref() || head != cursor.range_head.as_ref()).then_some(
        SeatSelectionCursor {
            anchor,
            range_head: head,
        },
    )
}

/// Presentation-order navigation for one axis.
#[derive(Debug)]
pub struct LinearNavDelegate<T: ?Sized> {
    orientation: Orientation,
    wrap: bool,
    page_size: usize,
    topology: PhantomData<fn(&T)>,
}

impl<T: ?Sized> LinearNavDelegate<T> {
    /// Configures the axis, edge wrapping, and page distance in presentation slots.
    /// Page distance is at least one.
    pub fn new(orientation: Orientation, wrap: bool, page_size: usize) -> Self {
        Self {
            orientation,
            wrap,
            page_size: page_size.max(1),
            topology: PhantomData,
        }
    }

    /// Resolves arrows, Home/End and PageUp/PageDown. Pages count presentation slots,
    /// continue past an ineligible landing slot and clamp at the boundary.
    pub fn navigate_key<'a, K: Eq>(
        &self,
        topology: &'a T,
        from: Option<&K>,
        key: &KeyCode,
    ) -> Option<&'a K>
    where
        T: CollectionTopology<K>,
    {
        let mut order = topology.presentation_order();
        let focusable = |key: &&K| topology.eligibility(key).is_focusable();
        match key {
            KeyCode::Arrow(direction) => self.navigate(topology, from, *direction),
            KeyCode::Home => order.find(focusable),
            KeyCode::End => order.rfind(focusable),
            KeyCode::PageUp => linear_step(topology, order.rev(), from, self.page_size, false),
            KeyCode::PageDown => linear_step(topology, order, from, self.page_size, false),
            _ => None,
        }
    }
}

impl<K: Eq, T: CollectionTopology<K> + ?Sized> NavDelegate<K> for LinearNavDelegate<T> {
    type Topology = T;

    fn navigate<'a>(
        &self,
        topology: &'a T,
        from: Option<&K>,
        direction: NavDirection,
    ) -> Option<&'a K> {
        let order = topology.presentation_order();
        match (self.orientation, direction) {
            (Orientation::Horizontal, NavDirection::Right)
            | (Orientation::Vertical, NavDirection::Down) => {
                linear_step(topology, order, from, 1, self.wrap)
            }
            (Orientation::Horizontal, NavDirection::Left)
            | (Orientation::Vertical, NavDirection::Up) => {
                linear_step(topology, order.rev(), from, 1, self.wrap)
            }
            _ => None,
        }
    }
}

fn linear_step<'a, K: Eq + 'a>(
    topology: &(impl CollectionTopology<K> + ?Sized),
    mut order: impl Iterator<Item = &'a K>,
    from: Option<&K>,
    distance: usize,
    wrap: bool,
) -> Option<&'a K> {
    let focusable = |key: &K| topology.eligibility(key).is_focusable();
    let Some(from) = from else {
        return order.find(|key| focusable(key));
    };
    let mut edge = None;
    let found = order.any(|key| {
        if key == from {
            return true;
        }
        if edge.is_none() && focusable(key) {
            edge = Some(key);
        }
        false
    });
    if !found {
        return edge;
    }
    let mut last = None;
    for (index, key) in order.enumerate() {
        if focusable(key) {
            if index >= distance - 1 {
                return Some(key);
            }
            last = Some(key);
        }
    }
    last.or(edge.filter(|_| wrap))
}

/// Zero-based coordinates of an occupied grid slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridCell {
    /// Zero-based row coordinate.
    pub row: usize,
    /// Zero-based column coordinate.
    pub column: usize,
}

/// Adds grid position lookup to the logical collection topology.
pub trait GridTopology<K>: CollectionTopology<K> {
    /// Returns the occupied grid slot for a key, when present.
    fn cell(&self, key: &K) -> Option<GridCell>;
}

/// Directional navigation over a sparse grid. Keep a desired column per seat
/// when navigating several rows through [`Self::navigate_with_column`].
#[derive(Debug)]
pub struct GridNavDelegate<T: ?Sized>(PhantomData<fn(&T)>);

impl<T: ?Sized> Default for GridNavDelegate<T> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

/// A logical grid step distinguishes a true edge from blocked cells in that direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridNavStep<'a, K> {
    /// An eligible key was found in the requested direction.
    Target(&'a K),
    /// The grid contains no cell in the requested direction.
    Boundary,
    /// No eligible destination was found among the available cells.
    Blocked,
}

impl<T: ?Sized> GridNavDelegate<T> {
    /// Resolves a grid step to an eligible key and updates the desired column.
    pub fn navigate_with_column<'a, K>(
        &self,
        topology: &'a T,
        from: Option<&K>,
        direction: NavDirection,
        desired_column: &mut Option<usize>,
    ) -> Option<&'a K>
    where
        T: GridTopology<K>,
    {
        match self.step_with_column(topology, from, direction, desired_column) {
            GridNavStep::Target(key) => Some(key),
            GridNavStep::Boundary | GridNavStep::Blocked => None,
        }
    }

    /// Resolves a grid step while preserving the preferred column during vertical navigation.
    /// Distinguishes an empty direction from one whose cells are all ineligible.
    pub fn step_with_column<'a, K>(
        &self,
        topology: &'a T,
        from: Option<&K>,
        direction: NavDirection,
        desired_column: &mut Option<usize>,
    ) -> GridNavStep<'a, K>
    where
        T: GridTopology<K>,
    {
        use Ordering::{Equal, Greater, Less};

        let mut cells = topology
            .presentation_order()
            .filter_map(|key| Some((key, topology.cell(key)?)));
        let focusable = |key: &K| topology.eligibility(key).is_focusable();
        let Some(origin) = from.and_then(|key| topology.cell(key)) else {
            let Some((key, cell)) = cells.find(|(key, _)| focusable(key)) else {
                return GridNavStep::Blocked;
            };
            *desired_column = Some(cell.column);
            return GridNavStep::Target(key);
        };
        let (row, column) = match direction {
            NavDirection::Up => (Less, Equal),
            NavDirection::Down => (Greater, Equal),
            NavDirection::Left => (Equal, Less),
            NavDirection::Right => (Equal, Greater),
            NavDirection::UpLeft => (Less, Less),
            NavDirection::UpRight => (Less, Greater),
            NavDirection::DownLeft => (Greater, Less),
            NavDirection::DownRight => (Greater, Greater),
        };
        let desired = if column == Equal {
            desired_column.unwrap_or(origin.column)
        } else {
            origin.column
        };
        let mut direction_has_cells = false;
        let next = cells
            .filter(|(_, cell)| {
                let in_direction = cell.row.cmp(&origin.row) == row
                    && (column == Equal || cell.column.cmp(&origin.column) == column);
                direction_has_cells |= in_direction;
                in_direction
            })
            .filter(|(key, _)| focusable(key))
            .min_by_key(|(_, cell)| {
                (
                    cell.row.abs_diff(origin.row),
                    cell.column.abs_diff(desired),
                    cell.column,
                )
            });
        let Some((key, cell)) = next else {
            return if direction_has_cells {
                GridNavStep::Blocked
            } else {
                GridNavStep::Boundary
            };
        };
        *desired_column = Some(if column == Equal {
            desired
        } else {
            cell.column
        });
        GridNavStep::Target(key)
    }
}

impl<K, T: GridTopology<K> + ?Sized> NavDelegate<K> for GridNavDelegate<T> {
    type Topology = T;

    fn navigate<'a>(
        &self,
        topology: &'a T,
        from: Option<&K>,
        direction: NavDirection,
    ) -> Option<&'a K> {
        self.navigate_with_column(topology, from, direction, &mut None)
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use super::*;

    const LIVE: ItemEligibility = ItemEligibility::all();

    struct Topology<'a, K> {
        order: &'a [K],
        flags: &'a [ItemEligibility],
    }

    impl<K: Eq> CollectionTopology<K> for Topology<'_, K> {
        fn eligibility(&self, key: &K) -> ItemEligibility {
            self.presentation_index(key)
                .map_or(ItemEligibility::empty(), |i| self.flags[i])
        }

        fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a K>
        where
            K: 'a,
        {
            self.order.iter()
        }
    }

    fn mask(keys: &[u8], members: impl IntoIterator<Item = u8>) -> u8 {
        let mut mask = 0;
        for key in members {
            let bit = 1 << keys.iter().position(|&candidate| candidate == key).unwrap();
            assert_eq!(mask & bit, 0, "a key was reported twice");
            mask |= bit;
        }
        mask
    }

    fn assert_membership(
        keys: &[u8],
        selection: &SelectionCore<u8>,
        delta: &SelectionDelta<u8>,
        before: u8,
        after: u8,
    ) {
        assert_eq!(mask(keys, selection.iter().copied()), after);
        assert_eq!(mask(keys, delta.added.iter().copied()), after & !before);
        assert_eq!(mask(keys, delta.removed.iter().copied()), before & !after);
    }

    #[test]
    fn selection_matches_every_three_step_sequence_on_three_keys_and_two_seats() {
        let keys = [9, 1, 5];
        let commands = 2 * 3 * keys.len();
        for mode in [SelectionMode::Single, SelectionMode::Multiple] {
            for eligible in 0..8u8 {
                let flags = std::array::from_fn::<_, 3, _>(|index| {
                    if eligible & (1 << index) != 0 {
                        LIVE
                    } else {
                        LIVE - ItemEligibility::SELECTABLE
                    }
                });
                let topology = Topology {
                    order: &keys,
                    flags: &flags,
                };
                for mut trace in 0..commands.pow(3) {
                    let mut selection = SelectionCore::new(mode);
                    let mut delta = SelectionDelta::default();
                    let mut membership = 0;
                    let mut cursors = [None::<(usize, usize)>; 2];
                    for _ in 0..3 {
                        let command = trace % commands;
                        trace /= commands;
                        let key = command % keys.len();
                        let seat = (command / keys.len()) % 2;
                        let operation = command / (keys.len() * 2);
                        let modifiers = Modifiers {
                            shift: operation == 2,
                            ctrl: operation == 1 && seat == 0,
                            meta: operation == 1 && seat == 1,
                            ..Modifiers::default()
                        };
                        let before = membership;
                        let bit = 1 << key;
                        if eligible & bit != 0 {
                            match (mode, operation, cursors[seat]) {
                                (SelectionMode::Multiple, 1, _) => {
                                    membership ^= bit;
                                    cursors[seat] = Some((key, key));
                                }
                                (SelectionMode::Multiple, 2, Some((anchor, _))) => {
                                    membership = (anchor.min(key)..=anchor.max(key))
                                        .fold(0, |mask, index| mask | (1 << index))
                                        & eligible;
                                    cursors[seat] = Some((anchor, key));
                                }
                                _ => {
                                    membership = bit;
                                    cursors[seat] = Some((key, key));
                                }
                            }
                        }
                        selection.select_with_modifiers(
                            SeatId(seat as u32),
                            &keys[key],
                            modifiers,
                            &topology,
                            &mut delta,
                        );
                        assert_membership(&keys, &selection, &delta, before, membership);
                        for (seat, expected) in cursors.into_iter().enumerate() {
                            let actual = selection.cursor(SeatId(seat as u32));
                            assert_eq!(
                                actual.and_then(|cursor| cursor.anchor),
                                expected.map(|(anchor, _)| keys[anchor])
                            );
                            assert_eq!(
                                actual.and_then(|cursor| cursor.range_head),
                                expected.map(|(_, head)| keys[head])
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn interleaved_shifts_retract_from_their_own_anchors() {
        let keys = [0, 1, 2, 3, 4, 5];
        let topology = Topology {
            order: &keys,
            flags: &[LIVE; 6],
        };
        let mut selection = SelectionCore::new(SelectionMode::Multiple);
        let mut delta = SelectionDelta::default();
        let seats = [SeatId::PRIMARY, SeatId(u32::MAX)];
        let mut before = 0;
        for (seat, key, op, after) in [
            (0, 1, SelectionOp::Replace, 0b000010),
            (1, 4, SelectionOp::Replace, 0b010000),
            (0, 5, SelectionOp::Extend, 0b111110),
            (1, 2, SelectionOp::Extend, 0b011100),
            (0, 0, SelectionOp::Extend, 0b000011),
            (1, 5, SelectionOp::Extend, 0b110000),
        ] {
            selection.select(seats[seat], &key, op, &topology, &mut delta);
            assert_membership(&keys, &selection, &delta, before, after);
            before = after;
        }
        assert_eq!(selection.cursor(seats[0]).unwrap().anchor, Some(1));
        assert_eq!(selection.cursor(seats[1]).unwrap().anchor, Some(4));
    }

    #[test]
    fn an_item_disabled_after_mount_is_skipped_by_extend_and_select_all() {
        let keys = *b"ABC";
        let initial = Topology {
            order: &keys,
            flags: &[LIVE; 3],
        };
        let disabled = Topology {
            order: &keys,
            flags: &[
                LIVE,
                LIVE - (ItemEligibility::SELECTABLE | ItemEligibility::FOCUSABLE),
                LIVE,
            ],
        };
        let mut selection = SelectionCore::new(SelectionMode::Multiple);
        let mut delta = SelectionDelta::default();
        let seat = SeatId::PRIMARY;
        selection.select(seat, &b'A', SelectionOp::Replace, &initial, &mut delta);
        selection.select(seat, &b'C', SelectionOp::Extend, &initial, &mut delta);
        selection.select_with_modifiers(
            seat,
            &b'C',
            Modifiers {
                shift: true,
                ctrl: true,
                ..Modifiers::default()
            },
            &disabled,
            &mut delta,
        );
        assert_membership(&keys, &selection, &delta, 0b111, 0b101);
        selection.select_all(&initial, &mut delta);
        selection.select_all(&disabled, &mut delta);
        assert_membership(&keys, &selection, &delta, 0b111, 0b101);
        let hidden = Topology {
            order: &keys,
            flags: &[
                LIVE - ItemEligibility::EXISTS,
                LIVE - ItemEligibility::VISIBLE,
                LIVE - ItemEligibility::FOCUSABLE,
            ],
        };
        selection.select_all(&hidden, &mut delta);
        assert_membership(&keys, &selection, &delta, 0b101, 0b100);
    }

    #[test]
    fn deleted_anchor_proposes_nearest_neighbor_and_waits_for_acceptance() {
        let previous = Topology {
            order: &[1, 9, 8, 2],
            flags: &[LIVE; 4],
        };
        let current = Topology {
            order: &[1, 8, 2],
            flags: &[LIVE; 3],
        };
        let seat = SeatId::PRIMARY;
        let mut selection = SelectionCore::new(SelectionMode::Multiple);
        let mut delta = SelectionDelta::default();
        selection.select_all(&previous, &mut delta);
        selection.set_cursor(
            seat,
            SeatSelectionCursor {
                anchor: Some(9),
                range_head: Some(2),
            },
        );

        let proposal = selection
            .reanchor_with_topology(seat, &previous, &current)
            .unwrap();
        assert_eq!(
            proposal,
            SeatSelectionCursor {
                anchor: Some(8),
                range_head: Some(2)
            }
        );
        selection.retain_with_topology(
            &previous,
            &current,
            &mut delta,
            |proposing_seat, cursor| {
                assert_eq!(proposing_seat, seat);
                assert_eq!((cursor.anchor, cursor.range_head), (Some(&8), Some(&2)));
                false
            },
        );
        assert_eq!(delta.removed, [9]);
        assert_eq!(selection.cursor(seat).unwrap().anchor, Some(9));

        selection.set_cursor(seat, proposal);
        assert_eq!(selection.cursor(seat).unwrap().anchor, Some(8));
        assert!(
            selection
                .reanchor_with_topology(seat, &previous, &current)
                .is_none()
        );
        let empty = Topology {
            order: &[],
            flags: &[],
        };
        selection.retain_with_topology(&current, &empty, &mut delta, |_, _| true);
        assert!(selection.cursor(seat).is_none());
        assert!(selection.is_empty());
        assert_eq!(delta.removed.len(), 3);
    }

    #[test]
    fn range_contributions_match_small_set_union_on_growth_shrink_and_overlap() {
        let keys = [0, 1, 2];
        let topology = Topology {
            order: &keys,
            flags: &[LIVE; 3],
        };
        let included = |set: u8| keys.iter().filter(move |&&key| set & (1 << key) != 0);
        for baseline in 0..8 {
            for first in 0..8 {
                for other in 0..8 {
                    for next in 0..8 {
                        let mut selection = SelectionCore::new(SelectionMode::Multiple);
                        let mut delta = SelectionDelta::default();
                        for key in included(baseline) {
                            selection.add(key, &topology, &mut delta);
                        }
                        let mut ranges = [0, 0];
                        for (seat, new_range) in [(0, first), (1, other), (0, next), (1, 0), (0, 0)]
                        {
                            let before = baseline | ranges[0] | ranges[1];
                            ranges[seat] = new_range;
                            selection.apply_range_contribution(
                                SeatId(seat as u32),
                                included(new_range),
                                &topology,
                                &mut delta,
                            );
                            assert_membership(
                                &keys,
                                &selection,
                                &delta,
                                before,
                                baseline | ranges[0] | ranges[1],
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn finishing_and_editing_a_marquee_settles_its_membership() {
        let keys = [0, 1, 2];
        let topology = Topology {
            order: &keys,
            flags: &[LIVE; 3],
        };
        let mut selection = SelectionCore::new(SelectionMode::Multiple);
        let mut delta = SelectionDelta::default();
        let seat = SeatId::PRIMARY;
        selection.add(&0, &topology, &mut delta);
        selection.apply_range_contribution(seat, [&0, &1, &2], &topology, &mut delta);
        selection.remove(&1, &mut delta);
        selection.finish_range_contribution(seat);
        selection.apply_range_contribution(seat, [], &topology, &mut delta);
        assert_membership(&keys, &selection, &delta, 0b101, 0b101);
        selection.clear(&mut delta);
        assert_membership(&keys, &selection, &delta, 0b101, 0);

        let mut single = SelectionCore::default();
        single.apply_range_contribution(seat, [&0, &1], &topology, &mut delta);
        assert_membership(&keys, &single, &delta, 0, 1);
        single.apply_range_contribution(seat, [&2], &topology, &mut delta);
        assert_membership(&keys, &single, &delta, 1, 4);
        single.add(&2, &topology, &mut delta);
        single.apply_range_contribution(seat, [], &topology, &mut delta);
        assert_membership(&keys, &single, &delta, 4, 4);
        single.select_all(&topology, &mut delta);
        assert_membership(&keys, &single, &delta, 4, 1);
    }

    #[derive(Debug)]
    struct TrackedKey(u8, Rc<Cell<usize>>);

    impl Clone for TrackedKey {
        fn clone(&self) -> Self {
            self.1.set(self.1.get() + 1);
            Self(self.0, Rc::clone(&self.1))
        }
    }

    impl PartialEq for TrackedKey {
        fn eq(&self, other: &Self) -> bool {
            self.0 == other.0
        }
    }

    impl Eq for TrackedKey {}

    impl Hash for TrackedKey {
        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
            self.0.hash(state);
        }
    }

    #[test]
    fn warmed_range_and_marquee_reuse_buffers_and_unchanged_keys() {
        let counts = std::array::from_fn::<_, 4, _>(|_| Rc::new(Cell::new(0)));
        let keys = std::array::from_fn::<_, 4, _>(|i| TrackedKey(i as u8, Rc::clone(&counts[i])));
        let topology = Topology {
            order: &keys,
            flags: &[LIVE; 4],
        };
        let mut selection = SelectionCore::new(SelectionMode::Multiple);
        let mut delta = SelectionDelta::default();
        let seat = SeatId::PRIMARY;
        selection.select(seat, &keys[0], SelectionOp::Replace, &topology, &mut delta);
        for _ in 0..4 {
            selection.select(seat, &keys[3], SelectionOp::Extend, &topology, &mut delta);
            selection.select(seat, &keys[1], SelectionOp::Extend, &topology, &mut delta);
            selection.apply_range_contribution(seat, &keys[2..], &topology, &mut delta);
            selection.apply_range_contribution(seat, [], &topology, &mut delta);
        }
        let allocations = allocation_counter::measure(|| {
            for _ in 0..16 {
                selection.select(seat, &keys[3], SelectionOp::Extend, &topology, &mut delta);
                counts.iter().for_each(|count| count.set(0));
                selection.select(seat, &keys[3], SelectionOp::Extend, &topology, &mut delta);
                assert!(delta.is_empty());
                assert!(counts.iter().all(|count| count.get() == 0));
                selection.select(seat, &keys[1], SelectionOp::Extend, &topology, &mut delta);
                assert_eq!(counts[0].get(), 0);
                selection.apply_range_contribution(seat, &keys[2..], &topology, &mut delta);
                counts.iter().for_each(|count| count.set(0));
                selection.apply_range_contribution(seat, &keys[2..], &topology, &mut delta);
                assert!(delta.is_empty());
                assert!(counts.iter().all(|count| count.get() == 0));
                selection.apply_range_contribution(seat, [], &topology, &mut delta);
            }
        });
        assert_eq!(allocations.count_total, 0);
    }

    #[test]
    fn overlapping_marquees_reuse_spilled_claim_buffers() {
        let keys = [0, 1, 2, 3];
        let topology = Topology {
            order: &keys,
            flags: &[LIVE; 4],
        };
        let mut selection = SelectionCore::new(SelectionMode::Multiple);
        let mut delta = SelectionDelta::default();
        let mut cycle = || {
            for seat in 0..4 {
                selection.apply_range_contribution(SeatId(seat), &keys, &topology, &mut delta);
                assert_eq!(selection.len(), keys.len());
            }
            for seat in 0..4 {
                selection.apply_range_contribution(SeatId(seat), [], &topology, &mut delta);
                assert_eq!(selection.is_empty(), seat == 3);
            }
        };
        for _ in 0..4 {
            cycle();
        }
        let allocations = allocation_counter::measure(|| {
            for _ in 0..16 {
                cycle();
            }
        });
        assert_eq!(allocations.count_total, 0);
    }

    #[test]
    fn linear_navigation_skips_live_ineligible_items_and_handles_edges() {
        let order = [0, 1, 2, 3, 4, 5];
        let topology = Topology {
            order: &order,
            flags: &[
                LIVE - ItemEligibility::VISIBLE,
                LIVE,
                LIVE - ItemEligibility::FOCUSABLE,
                LIVE,
                LIVE - ItemEligibility::EXISTS,
                LIVE,
            ],
        };
        let linear = LinearNavDelegate::new(Orientation::Vertical, true, 2);
        for (from, key, expected) in [
            (None, KeyCode::Home, Some(1)),
            (None, KeyCode::End, Some(5)),
            (Some(1), KeyCode::Arrow(NavDirection::Down), Some(3)),
            (Some(5), KeyCode::Arrow(NavDirection::Down), Some(1)),
            (Some(1), KeyCode::Arrow(NavDirection::Up), Some(5)),
            (Some(3), KeyCode::Arrow(NavDirection::Right), None),
            (Some(1), KeyCode::PageDown, Some(3)),
            (Some(5), KeyCode::PageUp, Some(3)),
            (Some(2), KeyCode::PageUp, Some(1)),
            (Some(5), KeyCode::PageDown, None),
        ] {
            assert_eq!(
                linear.navigate_key(&topology, from.as_ref(), &key).copied(),
                expected
            );
        }
        let horizontal = LinearNavDelegate::new(Orientation::Horizontal, false, 1);
        assert_eq!(
            horizontal.navigate(&topology, Some(&5), NavDirection::Right),
            None
        );
        assert_eq!(
            horizontal.navigate(&topology, Some(&5), NavDirection::Left),
            Some(&3)
        );
    }

    #[test]
    fn linear_navigation_matches_all_small_eligibility_masks() {
        let order = [3, 1, 9, 2];
        for eligible in 0..16 {
            let flags = std::array::from_fn::<_, 4, _>(|index| {
                if eligible & (1 << index) != 0 {
                    LIVE
                } else {
                    LIVE - ItemEligibility::FOCUSABLE
                }
            });
            let topology = Topology {
                order: &order,
                flags: &flags,
            };
            let live = |index: &usize| eligible & (1 << index) != 0;
            for wrap in [false, true] {
                for (orientation, backwards, forwards) in [
                    (Orientation::Vertical, NavDirection::Up, NavDirection::Down),
                    (
                        Orientation::Horizontal,
                        NavDirection::Left,
                        NavDirection::Right,
                    ),
                ] {
                    let navigation = LinearNavDelegate::new(orientation, wrap, 2);
                    for index in 0..4 {
                        let mut forward =
                            (index + 1..4).chain((0..index).take(if wrap { index } else { 0 }));
                        let mut backward = (0..index)
                            .rev()
                            .chain((index + 1..4).rev().take(if wrap { 3 - index } else { 0 }));
                        for (direction, expected) in [
                            (forwards, forward.find(live)),
                            (backwards, backward.find(live)),
                        ] {
                            assert_eq!(
                                navigation.navigate(&topology, Some(&order[index]), direction),
                                expected.map(|index| &order[index])
                            );
                        }
                        assert_eq!(
                            navigation.navigate_key(&topology, Some(&order[index]), &KeyCode::Home),
                            (0..4).find(live).map(|index| &order[index])
                        );
                        assert_eq!(
                            navigation.navigate_key(&topology, Some(&order[index]), &KeyCode::End),
                            (0..4).rev().find(live).map(|index| &order[index])
                        );
                        let page_down = (index + 2..4)
                            .find(live)
                            .or_else(|| (index + 1..4).rev().find(live));
                        let page_up = index
                            .checked_sub(2)
                            .and_then(|landing| (0..=landing).rev().find(live))
                            .or_else(|| (0..index).find(live));
                        assert_eq!(
                            navigation.navigate_key(
                                &topology,
                                Some(&order[index]),
                                &KeyCode::PageDown
                            ),
                            page_down.map(|index| &order[index])
                        );
                        assert_eq!(
                            navigation.navigate_key(
                                &topology,
                                Some(&order[index]),
                                &KeyCode::PageUp
                            ),
                            page_up.map(|index| &order[index])
                        );
                    }
                }
            }
        }
    }

    struct Grid<'a>(Topology<'a, usize>, &'a [GridCell]);

    impl CollectionTopology<usize> for Grid<'_> {
        fn eligibility(&self, key: &usize) -> ItemEligibility {
            self.0.eligibility(key)
        }

        fn presentation_order<'a>(&'a self) -> impl DoubleEndedIterator<Item = &'a usize>
        where
            usize: 'a,
        {
            self.0.presentation_order()
        }
    }

    impl GridTopology<usize> for Grid<'_> {
        fn cell(&self, key: &usize) -> Option<GridCell> {
            self.1.get(*key).copied()
        }
    }

    #[test]
    fn sparse_grid_retains_desired_column_and_skips_ineligible_cells() {
        let grid = Grid(
            Topology {
                order: &[0, 1, 2, 3, 4, 5, 6],
                flags: &[
                    LIVE,
                    LIVE - ItemEligibility::VISIBLE,
                    LIVE,
                    LIVE - ItemEligibility::FOCUSABLE,
                    LIVE,
                    LIVE,
                    LIVE,
                ],
            },
            &[(0, 4), (1, 4), (2, 1), (2, 4), (4, 1), (4, 4), (4, 7)]
                .map(|(row, column)| GridCell { row, column }),
        );
        let navigation = GridNavDelegate::default();
        let mut desired = None;
        assert_eq!(
            navigation.step_with_column(&grid, Some(&2), NavDirection::Right, &mut desired),
            GridNavStep::Blocked
        );
        assert_eq!(
            navigation.step_with_column(&grid, Some(&0), NavDirection::Up, &mut desired),
            GridNavStep::Boundary
        );
        let mut from = Some(&0);
        for (direction, key, column) in [
            (NavDirection::Down, 2, 4),
            (NavDirection::Down, 5, 4),
            (NavDirection::Right, 6, 7),
            (NavDirection::Up, 2, 7),
            (NavDirection::Up, 0, 7),
        ] {
            from = navigation.navigate_with_column(&grid, from, direction, &mut desired);
            assert_eq!(from, Some(&key));
            assert_eq!(desired, Some(column));
        }
        assert_eq!(
            navigation.navigate(&grid, Some(&2), NavDirection::Down),
            Some(&4)
        );
        assert_eq!(
            navigation.navigate(&grid, Some(&2), NavDirection::Right),
            None
        );
        assert_eq!(
            navigation.navigate(&grid, Some(&0), NavDirection::DownLeft),
            Some(&2)
        );
    }

    #[test]
    fn sparse_grid_navigation_matches_each_four_direction_walk() {
        let keys = std::array::from_fn::<_, 9, _>(|index| index);
        let cells = keys.map(|index| GridCell {
            row: index / 3,
            column: index % 3,
        });
        for eligible in 0..(1 << keys.len()) {
            let flags = keys.map(|index| {
                if eligible & (1 << index) != 0 {
                    LIVE
                } else {
                    ItemEligibility::empty()
                }
            });
            let grid = Grid(
                Topology {
                    order: &keys,
                    flags: &flags,
                },
                &cells,
            );
            let navigation = GridNavDelegate::default();
            let live = |index: usize| eligible & (1 << index) != 0;
            for origin in keys {
                for preferred in 0..3usize {
                    for direction in [
                        NavDirection::Up,
                        NavDirection::Down,
                        NavDirection::Left,
                        NavDirection::Right,
                    ] {
                        let row = origin / 3;
                        let column = origin % 3;
                        let expected = match direction {
                            NavDirection::Left => (0..column)
                                .rev()
                                .map(|column| row * 3 + column)
                                .find(|&index| live(index)),
                            NavDirection::Right => (column + 1..3)
                                .map(|column| row * 3 + column)
                                .find(|&index| live(index)),
                            _ => {
                                let mut columns = [0, 1, 2];
                                columns.sort_by_key(|column: &usize| {
                                    (column.abs_diff(preferred), *column)
                                });
                                let nearest = |row| {
                                    columns
                                        .iter()
                                        .map(|column| row * 3 + column)
                                        .find(|&index| live(index))
                                };
                                if direction == NavDirection::Up {
                                    (0..row).rev().find_map(nearest)
                                } else {
                                    (row + 1..3).find_map(nearest)
                                }
                            }
                        };
                        let mut desired = Some(preferred);
                        assert_eq!(
                            navigation
                                .navigate_with_column(&grid, Some(&origin), direction, &mut desired)
                                .copied(),
                            expected
                        );
                        let next_column =
                            if matches!(direction, NavDirection::Left | NavDirection::Right) {
                                expected.map_or(preferred, |key| key % 3)
                            } else {
                                preferred
                            };
                        assert_eq!(desired, Some(next_column));
                    }
                }
            }
        }
    }
}
