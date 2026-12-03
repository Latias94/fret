//! Geometry for virtualized lists, grids, and trees.

use std::{collections::HashMap, hash::Hash, ops::Range};

use fret_core::{NodeId, NodeKind, NodeStyle, TreeId, UiTree, semantics::SemanticsRole};

/// A prefix-sum tree of positive finite band sizes. Updates recompute sums
/// from children, preserving small bands when a large band shrinks.
#[derive(Debug, Clone)]
pub struct SegmentTree {
    sums: Vec<f64>,
    leaves: usize,
    len: usize,
}

impl SegmentTree {
    pub fn new(sizes: Vec<f64>) -> Option<Self> {
        if !sizes.iter().copied().all(valid_size) {
            return None;
        }
        let len = sizes.len();
        let leaves = len.checked_next_power_of_two()?;
        let mut sums = vec![0.0; leaves.checked_mul(2)?];
        sums[leaves..leaves + len].copy_from_slice(&sizes);
        for node in (1..leaves).rev() {
            sums[node] = sums[node * 2] + sums[node * 2 + 1];
        }
        sums[1].is_finite().then_some(Self { sums, leaves, len })
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn total(&self) -> f64 {
        self.sums[1]
    }

    pub fn size(&self, band: usize) -> Option<f64> {
        (band < self.len).then(|| self.sums[self.leaves + band])
    }

    /// Returns the start of the band or the total if the index is past the end.
    pub fn prefix(&self, band: usize) -> f64 {
        if band >= self.len {
            return self.total();
        }
        self.descend(|middle, _| middle <= band).1
    }

    /// Returns the containing band, or `len()` at or beyond the end.
    pub fn lookup(&self, offset: f64) -> usize {
        let offset = offset.max(0.0);
        if offset >= self.total() {
            return self.len;
        }
        self.descend(|_, boundary| boundary <= offset).0
    }

    fn descend(&self, go_right: impl Fn(usize, f64) -> bool) -> (usize, f64) {
        let (mut node, mut start, mut step) = (1, 0, self.leaves / 2);
        let (mut lower, mut upper) = (0.0, self.total());
        while step > 0 {
            let left = node * 2;
            let middle = start + step;
            let boundary = (lower + self.sums[left]).min(upper);
            if go_right(middle, boundary) {
                start = middle;
                lower = boundary;
                node = left + 1;
            } else {
                upper = boundary;
                node = left;
            }
            step /= 2;
        }
        (start, lower)
    }

    /// Replaces a band in O(log n). Invalid sizes and overflowing sums leave the tree intact.
    pub fn resize(&mut self, band: usize, size: f64) -> Option<f64> {
        let old = self.size(band)?;
        if !valid_size(size) {
            return None;
        }
        let leaf = self.leaves + band;
        let mut staged = [0.0; usize::BITS as usize];
        let mut height = 0;
        let mut node = leaf;
        staged[0] = size;
        while node > 1 {
            staged[height + 1] = staged[height] + self.sums[node ^ 1];
            height += 1;
            node /= 2;
        }
        if !staged[height].is_finite() {
            return None;
        }
        for (level, &sum) in staged[..=height].iter().enumerate() {
            self.sums[leaf >> level] = sum;
        }
        Some(size - old)
    }

    fn sizes(&self) -> &[f64] {
        &self.sums[self.leaves..self.leaves + self.len]
    }
}

fn valid_size(size: f64) -> bool {
    size.is_finite() && size > 0.0
}

#[derive(Debug, Clone)]
pub enum SizeModel {
    Uniform(f64),
    Variable(SegmentTree),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ScrollAlign {
    Start,
    Center,
    End,
    #[default]
    Nearest,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ScrollAnchor {
    #[default]
    Start,
    /// Follows the end when the viewport was already at its scroll limit.
    End,
}

#[derive(Debug)]
pub struct ScrollFrame {
    original: f64,
    viewport: f64,
    band: Option<usize>,
    within: f64,
    follow_end: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StickyHeader {
    pub index: usize,
    /// Offset from the viewport start. The next header can make this negative.
    pub offset: f64,
}

#[derive(Debug, PartialEq)]
pub struct VirtualPlan {
    pub visible: Range<usize>,
    pub window: Range<usize>,
    pub pinned_indices: Vec<usize>,
    pub sticky: Option<StickyHeader>,
    pub scroll_offset: f64,
    pub scroll_delta: f64,
}

impl VirtualPlan {
    pub fn indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.window
            .clone()
            .chain(self.pinned_indices.iter().copied())
    }
}

/// Items fill cross-axis lanes in order. Each band has one main-axis size.
#[derive(Debug, Clone)]
pub struct VirtualAxis {
    items: usize,
    lanes: usize,
    sizes: SizeModel,
}

#[derive(Debug, Clone, Copy)]
pub enum BandInsert<'a> {
    Uniform(usize),
    Variable(&'a [f64]),
}

impl BandInsert<'_> {
    fn len(self) -> usize {
        match self {
            Self::Uniform(count) => count,
            Self::Variable(sizes) => sizes.len(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VirtualAxisError {
    BandRange,
    SizeModel,
    InvalidSize,
    Overflow,
}

impl std::fmt::Display for VirtualAxisError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::BandRange => "band range is outside the axis",
            Self::SizeModel => "inserted bands must use the axis size model",
            Self::InvalidSize => "band sizes must be positive and finite",
            Self::Overflow => "the resulting size or band count exceeds the axis range",
        })
    }
}

impl std::error::Error for VirtualAxisError {}

impl VirtualAxis {
    /// A variable axis requires one size per band, including a partial final band.
    pub fn new(items: usize, lanes: usize, sizes: SizeModel) -> Option<Self> {
        if lanes == 0 {
            return None;
        }
        let bands = items.div_ceil(lanes);
        let valid = match &sizes {
            SizeModel::Uniform(size) => valid_size(*size) && (bands as f64 * size).is_finite(),
            SizeModel::Variable(tree) => tree.len() == bands,
        };
        valid.then_some(Self {
            items,
            lanes,
            sizes,
        })
    }

    pub fn item_count(&self) -> usize {
        self.items
    }

    pub fn band_count(&self) -> usize {
        self.items.div_ceil(self.lanes)
    }

    pub fn total_size(&self) -> f64 {
        self.prefix(self.band_count())
    }

    pub fn prefix(&self, band: usize) -> f64 {
        match &self.sizes {
            SizeModel::Uniform(size) => band.min(self.band_count()) as f64 * size,
            SizeModel::Variable(tree) => tree.prefix(band),
        }
    }

    pub fn lookup(&self, offset: f64) -> usize {
        let offset = offset.max(0.0);
        match &self.sizes {
            SizeModel::Uniform(size) => {
                let bands = self.band_count();
                if offset >= self.total_size() {
                    return bands;
                }
                let band = ((offset / size) as usize).min(bands);
                if band < bands && self.prefix(band + 1) <= offset {
                    band + 1
                } else if self.prefix(band) > offset {
                    band.saturating_sub(1)
                } else {
                    band
                }
            }
            SizeModel::Variable(tree) => tree.lookup(offset),
        }
    }

    pub fn scroll_limit(&self, viewport: f64) -> f64 {
        (self.total_size() - viewport.max(0.0)).max(0.0)
    }

    pub fn scroll_to_index(
        &self,
        index: usize,
        align: ScrollAlign,
        offset: f64,
        viewport: f64,
    ) -> Option<f64> {
        if index >= self.items {
            return None;
        }
        let band = index / self.lanes;
        let start = self.prefix(band);
        let end = self.prefix(band + 1) - viewport.max(0.0);
        let limit = self.scroll_limit(viewport);
        let next = match align {
            ScrollAlign::Start => start,
            ScrollAlign::Center => start * 0.5 + end * 0.5,
            ScrollAlign::End => end,
            ScrollAlign::Nearest => offset.max(0.0).clamp(start.min(end), start.max(end)),
        };
        Some(next.clamp(0.0, limit))
    }

    pub fn page_offset(&self, offset: f64, viewport: f64, pages: f64) -> f64 {
        let viewport = viewport.max(0.0);
        let limit = self.scroll_limit(viewport);
        let offset = offset.max(0.0).min(limit);
        if limit == 0.0 || !pages.is_finite() {
            return offset;
        }
        (offset + viewport * pages).clamp(0.0, limit)
    }

    /// Samples the reading position before a resize or splice.
    pub fn begin_frame(&self, offset: f64, viewport: f64, anchor: ScrollAnchor) -> ScrollFrame {
        let original = if offset.is_finite() { offset } else { 0.0 };
        let viewport = viewport.max(0.0);
        let limit = self.scroll_limit(viewport);
        let offset = original.clamp(0.0, limit);
        let band = self
            .band_count()
            .checked_sub(1)
            .map(|last| self.lookup(offset).min(last));
        ScrollFrame {
            original,
            viewport,
            band,
            within: (offset - self.prefix(band.unwrap_or(0))).max(0.0),
            // A viewport reports its offset in f32 even when the axis sums are f64.
            follow_end: anchor == ScrollAnchor::End
                && (offset == limit || offset == f64::from(limit as f32)),
        }
    }

    pub fn resize(&mut self, band: usize, size: f64) -> Option<f64> {
        match &mut self.sizes {
            SizeModel::Variable(tree) => tree.resize(band, size),
            SizeModel::Uniform(_) => None,
        }
    }

    pub fn append(&mut self, insert: BandInsert<'_>) -> Result<(), VirtualAxisError> {
        let end = self.band_count();
        self.replace_bands(end..end, insert)
    }

    pub fn prepend(
        &mut self,
        insert: BandInsert<'_>,
        frame: &mut ScrollFrame,
    ) -> Result<(), VirtualAxisError> {
        self.splice(0..0, insert, frame)
    }

    /// Replaces whole bands and adjusts the captured reading position. Uniform
    /// splices take constant work. Variable splices rebuild the band sums.
    pub fn splice(
        &mut self,
        range: Range<usize>,
        insert: BandInsert<'_>,
        frame: &mut ScrollFrame,
    ) -> Result<(), VirtualAxisError> {
        self.replace_bands(range.clone(), insert)?;
        if self.items == 0 {
            frame.band = None;
            frame.within = 0.0;
        } else if let Some(band) = frame.band {
            if band >= range.end {
                frame.band = Some(band - range.len() + insert.len());
            } else if band >= range.start {
                frame.band = Some(range.start.min(self.band_count() - 1));
                frame.within = 0.0;
            }
        }
        Ok(())
    }

    fn replace_bands(
        &mut self,
        range: Range<usize>,
        insert: BandInsert<'_>,
    ) -> Result<(), VirtualAxisError> {
        use VirtualAxisError::{BandRange, InvalidSize, Overflow, SizeModel as Mismatch};

        if range.start > range.end || range.end > self.band_count() {
            return Err(BandRange);
        }
        let removed = self.items_at(range.end) - self.items_at(range.start);
        let items = insert
            .len()
            .checked_mul(self.lanes)
            .and_then(|added| (self.items - removed).checked_add(added))
            .ok_or(Overflow)?;
        match (&mut self.sizes, insert) {
            (SizeModel::Uniform(size), BandInsert::Uniform(_)) => {
                if !(items.div_ceil(self.lanes) as f64 * *size).is_finite() {
                    return Err(Overflow);
                }
            }
            (SizeModel::Variable(tree), BandInsert::Variable(sizes)) => {
                if !sizes.iter().copied().all(valid_size) {
                    return Err(InvalidSize);
                }
                if !range.is_empty() || !sizes.is_empty() {
                    let updated = tree.sizes()[..range.start]
                        .iter()
                        .chain(sizes)
                        .chain(&tree.sizes()[range.end..]);
                    *tree = SegmentTree::new(updated.copied().collect()).ok_or(Overflow)?;
                }
            }
            _ => return Err(Mismatch),
        }
        self.items = items;
        Ok(())
    }

    /// Plans a half-open visible range, an overscanned range, and extra resident
    /// items. Overscan counts bands. Sticky header item indices must be sorted.
    pub fn plan(
        &self,
        frame: &ScrollFrame,
        overscan: usize,
        sticky_headers: &[usize],
        pinned_indices: &[usize],
    ) -> VirtualPlan {
        let limit = self.scroll_limit(frame.viewport);
        let scroll = if frame.follow_end {
            limit
        } else {
            frame.band.map_or(0.0, |band| {
                let start = self.prefix(band);
                (start + frame.within)
                    .min(self.prefix(band.saturating_add(1)))
                    .min(limit)
            })
        };
        let first = self.lookup(scroll);
        let start = self.items_at(first);
        let end = (scroll + frame.viewport).min(self.total_size());
        let (visible, window, sticky) = if end > scroll {
            let last = self.lookup(end);
            let past = last.saturating_add(usize::from(self.prefix(last) < end));
            (
                start..self.items_at(past),
                self.items_at(first.saturating_sub(overscan))
                    ..self.items_at(past.saturating_add(overscan)),
                self.sticky(sticky_headers, first, scroll),
            )
        } else {
            (start..start, start..start, None)
        };
        let mut pinned_indices: Vec<_> = pinned_indices
            .iter()
            .copied()
            .chain(sticky.map(|header| header.index))
            .filter(|index| *index < self.items && !window.contains(index))
            .collect();
        pinned_indices.sort_unstable();
        pinned_indices.dedup();
        VirtualPlan {
            visible,
            window,
            pinned_indices,
            sticky,
            scroll_offset: scroll,
            scroll_delta: scroll - frame.original,
        }
    }

    fn sticky(&self, headers: &[usize], first: usize, scroll: f64) -> Option<StickyHeader> {
        let boundary = self.items_at(first.saturating_add(1));
        let next = headers.partition_point(|&index| index < boundary);
        let band = *headers.get(next.checked_sub(1)?)? / self.lanes;
        let index = headers[headers.partition_point(|&index| index < self.items_at(band))];
        let offset = headers
            .get(next)
            .filter(|&&index| index < self.items)
            .map_or(0.0, |next| {
                let size = self.prefix(band + 1) - self.prefix(band);
                (self.prefix(*next / self.lanes) - scroll - size).min(0.0)
            });
        Some(StickyHeader { index, offset })
    }

    fn items_at(&self, band: usize) -> usize {
        band.saturating_mul(self.lanes).min(self.items)
    }
}

/// Lifecycle of a retained row slot. Rebinding is where callers replace per-key content,
/// subscriptions, and transient state. Selection and other durable state stay keyed externally.
#[derive(Debug)]
pub enum PoolChange<'a, K> {
    Bind {
        key: &'a K,
        node: NodeId,
        previous: Option<&'a K>,
    },
    Remove {
        key: &'a K,
        node: NodeId,
    },
}

/// The binding of a physical [`NodePool`] slot when deferred work was captured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeSlotToken {
    tree: TreeId,
    node: NodeId,
    generation: u64,
}

impl NodeSlotToken {
    pub fn generation(self) -> u64 {
        self.generation
    }
}

#[derive(Debug, Clone, Copy)]
struct NodeSlot {
    node: NodeId,
    generation: u64,
}

/// Owns the row slots for one tree. The caller attaches and lays out slots under its container.
#[derive(Debug)]
pub struct NodePool<K> {
    live: HashMap<K, NodeSlot>,
    incoming: HashMap<K, usize>,
    ordered: Vec<Option<K>>,
    spare: Vec<(K, NodeSlot)>,
    tree: Option<TreeId>,
}

impl<K> Default for NodePool<K> {
    fn default() -> Self {
        Self {
            live: HashMap::new(),
            incoming: HashMap::new(),
            ordered: Vec::new(),
            spare: Vec::new(),
            tree: None,
        }
    }
}

impl<K: Eq + Hash> NodePool<K> {
    pub fn len(&self) -> usize {
        self.live.len()
    }

    pub fn is_empty(&self) -> bool {
        self.live.is_empty()
    }

    pub fn get(&self, key: &K) -> Option<NodeId> {
        Some(self.live.get(key)?.node)
    }

    pub fn nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.slots().map(|(_, node)| node)
    }

    /// Iterates all settled slot bindings. Reconciliation removes unused nodes.
    pub fn slots(&self) -> impl Iterator<Item = (&K, NodeId)> + '_ {
        self.live.iter().map(|(key, slot)| (key, slot.node))
    }

    /// Capture this with the logical key when scheduling dwell, edits, or a deferred drop.
    pub fn slot_token(&self, key: &K) -> Option<NodeSlotToken> {
        let slot = self.live.get(key)?;
        Some(NodeSlotToken {
            tree: self.tree?,
            node: slot.node,
            generation: slot.generation,
        })
    }

    /// Returns the still-live node for a captured binding. For work spanning multiple
    /// slots, resolve each endpoint before applying any effects.
    pub fn resolve_slot(&self, tree: &UiTree, key: &K, token: NodeSlotToken) -> Option<NodeId> {
        (tree.id() == token.tree
            && self.slot_token(key) == Some(token)
            && tree.kind(token.node).is_some())
        .then_some(token.node)
    }

    /// Publishes the role and set position of a resident item and returns its node.
    /// Pass the zero-based index and full parent count after reconciling, including for
    /// surviving keys. Use `None` for slots outside that set, such as list headers.
    /// The caller publishes the parent count on the container's `size_of_set`.
    /// For a slot that itself contains a collection, `child_count` is its full size.
    pub fn set_item_semantics(
        &self,
        tree: &mut UiTree,
        key: &K,
        role: SemanticsRole,
        position: Option<(usize, usize)>,
        child_count: Option<usize>,
    ) -> Option<NodeId> {
        if self.tree != Some(tree.id()) {
            return None;
        }
        let node = self.get(key).filter(|&node| tree.kind(node).is_some())?;
        let position = position
            .filter(|&(index, parent_count)| index < parent_count)
            .map(|(index, _)| index + 1);
        let current = tree.authored_semantics(node);
        if !current.is_some_and(|sem| {
            (sem.role, sem.position_in_set, sem.size_of_set) == (role, position, child_count)
        }) {
            let mut sem = current.cloned().unwrap_or_default();
            sem.role = role;
            sem.position_in_set = position;
            sem.size_of_set = child_count;
            tree.node_mut(node)
                .and_then(|mut node| node.set_semantics(Some(sem)))
                .unwrap_or_default();
        }
        Some(node)
    }

    /// Keeps surviving keys, recycles leaving slots, then removes excess slots from the tree.
    /// New keys bind in order of first occurrence. A surviving key retains its content,
    /// even if the pool was previously reconciled with a different factory.
    pub fn reconcile(
        &mut self,
        tree: &mut UiTree,
        keys: impl IntoIterator<Item = K>,
        change: impl FnMut(&mut UiTree, PoolChange<'_, K>),
    ) {
        if !self.use_tree(tree) {
            return;
        }
        self.reconcile_slots(tree, keys, change);
    }

    fn use_tree(&mut self, tree: &UiTree) -> bool {
        *self.tree.get_or_insert(tree.id()) == tree.id()
    }

    fn reconcile_slots(
        &mut self,
        tree: &mut UiTree,
        keys: impl IntoIterator<Item = K>,
        mut change: impl FnMut(&mut UiTree, PoolChange<'_, K>),
    ) {
        for key in keys {
            self.incoming.entry(key).or_insert_with(|| {
                let index = self.ordered.len();
                self.ordered.push(None);
                index
            });
        }
        let leaving = self.live.extract_if(|key, slot| {
            tree.kind(slot.node).is_none() || self.incoming.remove(key).is_none()
        });
        self.spare.extend(leaving);
        self.spare.retain(|(key, slot)| {
            let node = slot.node;
            let exists = tree.kind(node).is_some();
            if exists && slot.generation < u64::MAX {
                return true;
            }
            change(tree, PoolChange::Remove { key, node });
            if exists {
                let _ = tree.remove_subtree(node);
            }
            false
        });
        tree.reset_interactive_subtrees(self.spare.iter().map(|(_, slot)| slot.node));
        for (key, index) in self.incoming.drain() {
            self.ordered[index] = Some(key);
        }
        for key in self.ordered.drain(..).flatten() {
            let (previous, slot) = match self.spare.pop() {
                Some((old, mut slot)) => {
                    tree.rotate_semantic_ids(slot.node);
                    slot.generation += 1;
                    (Some(old), slot)
                }
                None => (
                    None,
                    NodeSlot {
                        node: tree.spawn(NodeKind::Box, NodeStyle::default()),
                        generation: 0,
                    },
                ),
            };
            change(
                tree,
                PoolChange::Bind {
                    key: &key,
                    node: slot.node,
                    previous: previous.as_ref(),
                },
            );
            self.live.insert(key, slot);
        }
        for (key, slot) in self.spare.drain(..) {
            let node = slot.node;
            change(tree, PoolChange::Remove { key: &key, node });
            let _ = tree.remove_subtree(node);
        }
    }
}
