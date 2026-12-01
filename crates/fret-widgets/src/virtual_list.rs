//! Axis geometry and keyed retained nodes for virtual lists, tables, and grids.

use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
    ops::Range,
};

use fret_core::{
    NodeId, NodeKind, NodeStyle, TreeError, TreeId, UiTree,
    layout::{FlexDirection, RootSizing},
    semantics::{Orientation, SemanticsRole},
};
use fret_data::{BlueprintError, DataStore};
use fret_data::{patch::MountedBlueprint, store::StoreId};

/// Positive band sizes and their prefix sums, stored bottom-up by segment length.
#[derive(Debug, Clone)]
pub struct SegmentTree {
    levels: Vec<Vec<f64>>,
}

impl SegmentTree {
    /// Builds in O(n). A missing right child contributes zero.
    pub fn new(sizes: Vec<f64>) -> Option<Self> {
        if !sizes.iter().copied().all(valid_size) {
            return None;
        }
        let mut levels = vec![sizes];
        while let Some(level) = levels.last().filter(|level| level.len() > 1) {
            levels.push(level.chunks(2).map(|pair| pair.iter().sum()).collect());
        }
        let tree = Self { levels };
        tree.total().is_finite().then_some(tree)
    }

    fn len(&self) -> usize {
        self.levels[0].len()
    }

    fn total(&self) -> f64 {
        self.levels
            .last()
            .and_then(|level| level.first())
            .copied()
            .unwrap_or(0.0)
    }

    /// Sum of sizes before `end`, clamped to the length of the axis.
    pub fn prefix(&self, end: usize) -> f64 {
        if end >= self.len() {
            return self.total();
        }
        self.descend(|index, _| index <= end).1
    }

    /// Band containing `offset`, or the length of the axis at or past the end.
    pub fn lookup(&self, offset: f64) -> usize {
        let offset = offset.max(0.0);
        if offset >= self.total() {
            return self.len();
        }
        self.descend(|_, boundary| boundary <= offset).0
    }

    fn descend(&self, go_right: impl Fn(usize, f64) -> bool) -> (usize, f64) {
        let (mut index, mut prefix, mut upper) = (0, 0.0, self.total());
        for (height, level) in self.levels.iter().enumerate().rev().skip(1) {
            index *= 2;
            if index + 1 == level.len() {
                continue;
            }
            // A rounded sum inside a segment cannot pass the segment's established end.
            let boundary = (prefix + level[index]).min(upper);
            if go_right((index + 1) << height, boundary) {
                prefix = boundary;
                index += 1;
            } else {
                upper = boundary;
            }
        }
        (index, prefix)
    }

    /// Replaces one size in O(log n), returning the change in total size.
    pub fn resize(&mut self, band: usize, size: f64) -> Option<f64> {
        let old = *self.levels[0].get(band)?;
        self.write(band, size)?;
        Some(size - old)
    }

    fn write(&mut self, band: usize, size: f64) -> Option<()> {
        if !valid_size(size) {
            return None;
        }
        let new_len = self.len().max(band.checked_add(1)?);
        let height = (usize::BITS - (new_len - 1).leading_zeros()) as usize;
        let mut sums = [0.0; usize::BITS as usize];
        sums[0] = size;
        for level in 0..height {
            let sibling = (band >> level) ^ 1;
            sums[level + 1] = sums[level] + self.levels[level].get(sibling).copied().unwrap_or(0.0);
        }
        if !sums[height].is_finite() {
            return None;
        }
        for (level, sum) in sums.into_iter().take(height + 1).enumerate() {
            if level == self.levels.len() {
                self.levels.push(Vec::new());
            }
            let entries = &mut self.levels[level];
            let index = band >> level;
            if index == entries.len() {
                entries.push(sum);
            } else {
                entries[index] = sum;
            }
        }
        Some(())
    }

    fn append(&mut self, sizes: &[f64]) -> Option<()> {
        let len = self.len();
        for &size in sizes {
            if self.write(self.len(), size).is_none() {
                let height = usize::BITS - len.saturating_sub(1).leading_zeros();
                self.levels.truncate(height as usize + 1);
                for (level, entries) in self.levels.iter_mut().enumerate() {
                    entries.truncate(len.div_ceil(1 << level));
                }
                if let Some(&last) = self.levels[0].last() {
                    self.write(len - 1, last)?;
                }
                return None;
            }
        }
        Some(())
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
pub enum ScrollAnchor {
    #[default]
    Start,
    /// Follows the end when the viewport starts the frame at the scroll limit.
    End,
}

/// Where a requested item band should sit within the viewport.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ScrollAlign {
    Start,
    Center,
    End,
    /// Scrolls the smallest distance needed to show the band, or as much of it as fits.
    #[default]
    Nearest,
}

/// Scroll input and compensation for a single frame on one axis.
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
    /// Position relative to the viewport start. The next header can push it negative.
    pub offset: f64,
}

#[derive(Debug, PartialEq)]
pub struct VirtualPlan {
    pub visible: Range<usize>,
    pub window: Range<usize>,
    /// Unique items outside `window`, including the active sticky header if needed.
    pub pinned_indices: Vec<usize>,
    pub sticky: Option<StickyHeader>,
    pub scroll_offset: f64,
    /// Add to the original scroll offset before positioning the rows in this plan.
    pub scroll_delta: f64,
    sampled_offset: f64,
}

impl VirtualPlan {
    pub fn indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.window
            .clone()
            .chain(self.pinned_indices.iter().copied())
    }

    /// Applies this frame's anchor correction to the native scroll viewport after laying out
    /// the final content extent. A later scroll invalidates the sampled reading position.
    #[must_use]
    pub fn apply_scroll_to_viewport(
        &self,
        tree: &mut UiTree,
        viewport: NodeId,
        orientation: Orientation,
    ) -> bool {
        if self.scroll_delta == 0.0 {
            return false;
        }
        let axis = scroll_axis(orientation);
        let limit = tree.scroll_limit(viewport)[axis];
        let signed = |offset| clamp_offset(offset, f64::from(limit.abs())) as f32 * limit.signum();
        let position = signed(self.scroll_offset);
        let mut offset = tree.scroll_offset(viewport);
        // Layout can already have clamped an out-of-range sample after a content shrink.
        if offset[axis] != signed(self.sampled_offset) || offset[axis] == position {
            return false;
        }
        offset[axis] = position;
        tree.set_scroll_offset(viewport, offset)
    }
}

/// Items are packed in bands of `lanes` items along the cross axis. A band's measured
/// size is shared by its items (typically the largest main-axis size in the band).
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum VirtualAxisError {
    #[error("band range is outside the axis")]
    BandRange,
    #[error("inserted bands must use the axis size model")]
    SizeModel,
    #[error("the resulting band count or size exceeds the axis range")]
    Overflow,
    #[error("variable band sizes must be positive and finite")]
    InvalidSize,
}

impl BandInsert<'_> {
    fn len(self) -> usize {
        match self {
            Self::Uniform(n) => n,
            Self::Variable(sizes) => sizes.len(),
        }
    }
}

impl VirtualAxis {
    /// The final band can be partial. A variable model needs one size per band.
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

    /// Number of logical items, including items outside the current window.
    pub fn item_count(&self) -> usize {
        self.items
    }

    pub fn total_size(&self) -> f64 {
        self.prefix(self.bands())
    }

    pub fn prefix(&self, band: usize) -> f64 {
        match &self.sizes {
            SizeModel::Uniform(size) => band.min(self.bands()) as f64 * size,
            SizeModel::Variable(tree) => tree.prefix(band),
        }
    }

    pub fn lookup(&self, offset: f64) -> usize {
        match &self.sizes {
            SizeModel::Variable(tree) => tree.lookup(offset),
            SizeModel::Uniform(size) => {
                let bands = self.bands();
                let band = ((offset / size) as usize).min(bands);
                if band < bands && self.prefix(band + 1) <= offset {
                    band + 1
                } else if self.prefix(band) > offset {
                    band.saturating_sub(1)
                } else {
                    band
                }
            }
        }
    }

    /// Returns the clamped scroll offset for the band containing `index`.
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
        let viewport = viewport.max(0.0);
        let limit = self.scroll_limit(viewport);
        let offset = clamp_offset(offset, limit);
        let band = index / self.lanes;
        let start = self.prefix(band);
        let end = self.prefix(band + 1) - viewport;
        let next = match align {
            ScrollAlign::Start => start,
            ScrollAlign::Center => start * 0.5 + end * 0.5,
            ScrollAlign::End => end,
            ScrollAlign::Nearest => offset.clamp(start.min(end), start.max(end)),
        };
        Some(next.clamp(0.0, limit))
    }

    /// Advances by a signed number of viewports and clamps to the current scroll range.
    pub fn page_offset(&self, offset: f64, viewport: f64, pages: f64) -> f64 {
        let viewport = viewport.max(0.0);
        let limit = self.scroll_limit(viewport);
        let offset = clamp_offset(offset, limit);
        if limit == 0.0 || viewport == 0.0 || !pages.is_finite() {
            return offset;
        }
        (offset + pages * viewport).clamp(0.0, limit)
    }

    /// Capture the reading position before edits. Use the resulting frame with this axis.
    pub fn begin_frame(&self, offset: f64, viewport: f64, anchor: ScrollAnchor) -> ScrollFrame {
        let original = if offset.is_finite() { offset } else { 0.0 };
        let viewport = viewport.max(0.0);
        let limit = self.scroll_limit(viewport);
        let offset = original.clamp(0.0, limit);
        let band = (self.items != 0).then(|| self.lookup(offset));
        ScrollFrame {
            original,
            viewport,
            band,
            within: (offset - self.prefix(band.unwrap_or(0))).max(0.0),
            follow_end: anchor == ScrollAnchor::End && limit - offset <= 1e-3,
        }
    }

    /// Reads the native viewport's current offset and page size into a virtualization frame.
    /// Both normal and reversed scroll ranges use positive distances from the layout origin here.
    pub fn begin_viewport_frame(
        &self,
        tree: &UiTree,
        viewport: NodeId,
        orientation: Orientation,
        anchor: ScrollAnchor,
    ) -> Option<ScrollFrame> {
        let bounds = tree.scroll_viewport_rect(viewport)?;
        let axis = scroll_axis(orientation);
        let offset = tree.scroll_offset(viewport)[axis].abs();
        let page = [bounds.width, bounds.height][axis];
        Some(self.begin_frame(f64::from(offset), f64::from(page), anchor))
    }

    /// Changes one band of a variable axis and returns the change in its size.
    pub fn resize(&mut self, band: usize, size: f64) -> Option<f64> {
        let SizeModel::Variable(tree) = &mut self.sizes else {
            return None;
        };
        tree.resize(band, size)
    }

    /// Extends the axis by full bands' worth of items, filling any unfinished band first.
    /// Appending variable sizes takes amortized O(log n) per band.
    pub fn append(&mut self, insert: BandInsert<'_>) -> Result<(), VirtualAxisError> {
        let end = self.bands();
        self.replace_bands(end..end, insert)
    }

    /// Prepends complete bands to preserve the lane membership and reading position of old items.
    pub fn prepend(
        &mut self,
        insert: BandInsert<'_>,
        frame: &mut ScrollFrame,
    ) -> Result<(), VirtualAxisError> {
        self.insert_bands(0, insert, frame)
    }

    /// Inserts bands at a boundary in the old axis, preserving the frame's reading position.
    pub fn insert_bands(
        &mut self,
        at: usize,
        insert: BandInsert<'_>,
        frame: &mut ScrollFrame,
    ) -> Result<(), VirtualAxisError> {
        self.splice(at..at, insert, frame)
    }

    /// Removes the bands in a half-open range, including only occupied lanes of a partial band.
    pub fn remove_bands(
        &mut self,
        range: Range<usize>,
        frame: &mut ScrollFrame,
    ) -> Result<(), VirtualAxisError> {
        let empty = match self.sizes {
            SizeModel::Uniform(_) => BandInsert::Uniform(0),
            SizeModel::Variable(_) => BandInsert::Variable(&[]),
        };
        self.splice(range, empty, frame)
    }

    /// Replaces a half-open band range. Uniform edits are O(1); interior variable edits are O(n).
    /// When the reading band is removed, reading resumes at the first replacement or successor,
    /// or the last remaining band when the edit removes the tail.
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
                frame.band = Some(range.start.min(self.bands().saturating_sub(1)));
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
        use VirtualAxisError as E;
        let bands = self.bands();
        if range.start > range.end || range.end > bands {
            return Err(E::BandRange);
        }
        let removed = self.items_at(range.end) - self.items_at(range.start);
        let items = insert
            .len()
            .checked_mul(self.lanes)
            .and_then(|count| count.checked_add(self.items - removed))
            .ok_or(E::Overflow)?;
        match (&mut self.sizes, insert) {
            (SizeModel::Uniform(size), BandInsert::Uniform(_)) => {
                if !(items.div_ceil(self.lanes) as f64 * *size).is_finite() {
                    return Err(E::Overflow);
                }
            }
            (SizeModel::Variable(tree), BandInsert::Variable(sizes)) => {
                if !sizes.iter().copied().all(valid_size) {
                    return Err(E::InvalidSize);
                }
                if range.start == bands {
                    tree.append(sizes).ok_or(E::Overflow)?;
                } else if !range.is_empty() || !sizes.is_empty() {
                    let leaves = &tree.levels[0];
                    let next = leaves[..range.start]
                        .iter()
                        .chain(sizes)
                        .chain(&leaves[range.end..]);
                    *tree = SegmentTree::new(next.copied().collect()).ok_or(E::Overflow)?;
                }
            }
            _ => return Err(E::SizeModel),
        }
        self.items = items;
        Ok(())
    }

    /// `overscan` counts bands. `sticky_headers` contains sorted item indices. If several
    /// headers share a band, its first header is used.
    /// Include the focused item's index in `pinned_indices` to keep its node resident.
    pub fn plan(
        &self,
        frame: &ScrollFrame,
        overscan: usize,
        sticky_headers: &[usize],
        pinned_indices: &[usize],
    ) -> VirtualPlan {
        let total = self.total_size();
        let limit = self.scroll_limit(frame.viewport);
        // Resolve against the final geometry so a transient shrink never clamps the anchor.
        let scroll = match frame.band {
            _ if frame.follow_end => limit,
            Some(band) => {
                let start = self.prefix(band);
                let size = self.prefix(band.saturating_add(1)) - start;
                (start + frame.within.min(size)).clamp(0.0, limit)
            }
            None => 0.0,
        };
        let first = self.lookup(scroll);
        let end = (scroll + frame.viewport).min(total);
        let items = |band| self.items_at(band);
        let (visible, window, sticky) = if end > scroll {
            let last = self.lookup(end);
            let past = last.saturating_add(usize::from(self.prefix(last) < end));
            let window =
                items(first.saturating_sub(overscan))..items(past.saturating_add(overscan));
            let sticky = self.sticky(sticky_headers, first, scroll);
            (items(first)..items(past), window, sticky)
        } else {
            let first = items(first);
            (first..first, first..first, None)
        };
        let mut seen = HashSet::new();
        let pinned_indices = pinned_indices
            .iter()
            .copied()
            .chain(sticky.map(|header| header.index))
            .filter(|&i| i < self.items && !window.contains(&i) && seen.insert(i))
            .collect();
        VirtualPlan {
            visible,
            window,
            pinned_indices,
            sticky,
            scroll_offset: scroll,
            scroll_delta: scroll - frame.original,
            sampled_offset: frame.original,
        }
    }

    fn sticky(&self, headers: &[usize], first: usize, scroll: f64) -> Option<StickyHeader> {
        let boundary = self.items_at(first.saturating_add(1));
        let next = headers.partition_point(|&index| index < boundary);
        let band = *headers.get(next.checked_sub(1)?)? / self.lanes;
        let first_item = self.items_at(band);
        let index = headers[headers.partition_point(|&index| index < first_item)];
        let mut offset = 0.0;
        if let Some(&next) = headers.get(next).filter(|&&i| i < self.items) {
            let size = self.prefix(band + 1) - self.prefix(band);
            offset = (self.prefix(next / self.lanes) - scroll - size).min(0.0);
        }
        Some(StickyHeader { index, offset })
    }

    fn bands(&self) -> usize {
        self.items.div_ceil(self.lanes)
    }

    fn items_at(&self, band: usize) -> usize {
        band.saturating_mul(self.lanes).min(self.items)
    }

    fn scroll_limit(&self, viewport: f64) -> f64 {
        (self.total_size() - viewport).max(0.0)
    }
}

fn clamp_offset(offset: f64, limit: f64) -> f64 {
    if offset.is_finite() {
        offset.clamp(0.0, limit)
    } else {
        0.0
    }
}

fn scroll_axis(orientation: Orientation) -> usize {
    usize::from(orientation == Orientation::Vertical)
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

impl<K> PoolChange<'_, K> {
    fn node(&self) -> NodeId {
        match self {
            Self::Bind { node, .. } | Self::Remove { node, .. } => *node,
        }
    }
}

/// Owns the row slots for one tree. The caller attaches and lays out slots under its container.
#[derive(Debug)]
pub struct NodePool<K> {
    live: HashMap<K, NodeId>,
    incoming: HashMap<K, usize>,
    ordered: Vec<Option<K>>,
    spare: Vec<(K, NodeId)>,
    tree: Option<TreeId>,
    mount_store: Option<StoreId>,
    mounts: HashMap<NodeId, MountedBlueprint>,
    axis: FlexDirection,
}

impl<K> Default for NodePool<K> {
    fn default() -> Self {
        Self {
            live: HashMap::new(),
            incoming: HashMap::new(),
            ordered: Vec::new(),
            spare: Vec::new(),
            tree: None,
            mount_store: None,
            mounts: HashMap::new(),
            axis: FlexDirection::Column,
        }
    }
}

impl<K: Eq + Hash> NodePool<K> {
    /// Creates a pool whose mounted templates fill the cross axis of this list direction.
    pub fn with_axis(axis: FlexDirection) -> Self {
        Self {
            axis,
            ..Self::default()
        }
    }

    pub fn len(&self) -> usize {
        self.live.len()
    }

    pub fn is_empty(&self) -> bool {
        self.live.is_empty()
    }

    pub fn get(&self, key: &K) -> Option<NodeId> {
        self.live.get(key).copied()
    }

    pub fn nodes(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.live.values().copied()
    }

    pub fn row_mount(&self, key: &K) -> Option<&MountedBlueprint> {
        self.mounts.get(&self.get(key)?)
    }

    pub fn row_mount_mut(&mut self, key: &K) -> Option<&mut MountedBlueprint> {
        self.mounts.get_mut(&self.get(key)?)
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
        mut change: impl FnMut(&mut UiTree, PoolChange<'_, K>),
    ) {
        if !self.use_tree(tree) {
            return;
        }
        let mut mounts = std::mem::take(&mut self.mounts);
        self.reconcile_slots(tree, keys, |tree, event| {
            let node = event.node();
            if mounts.remove(&node).is_some() && matches!(event, PoolChange::Bind { .. }) {
                let _ = tree.remove_children(node);
            }
            change(tree, event);
        });
        self.mounts = mounts;
    }

    /// Mounts one `.fret` subtree per resident key. The factory attaches and sizes the row slot,
    /// then returns a row mount created in the supplied tree and store. This attaches its root
    /// under the slot. Surviving keys keep their content, including any existing mounts.
    /// A failed row is discarded and can retry. To replace the content of a surviving key,
    /// first reconcile without that key.
    pub fn reconcile_templates(
        &mut self,
        tree: &mut UiTree,
        store: &mut DataStore,
        keys: impl IntoIterator<Item = K>,
        mut mount_row: impl FnMut(
            &mut UiTree,
            &mut DataStore,
            &K,
            NodeId,
        ) -> Result<MountedBlueprint, BlueprintError>,
    ) -> Result<(), BlueprintError> {
        if !self.use_tree(tree) || !self.mounts.is_empty() && self.mount_store != Some(store.id()) {
            return Err(BlueprintError::new(
                Default::default(),
                "row pool belongs to a different tree or store",
            ));
        }
        self.mount_store = Some(store.id());
        let mut mounts = std::mem::take(&mut self.mounts);
        let mut failure = None;
        let axis = self.axis;
        self.reconcile_slots(tree, keys, |tree, event| {
            let node = event.node();
            if let Some(mut mount) = mounts.remove(&node) {
                mount.unmount(tree, store);
            }
            let PoolChange::Bind { key, .. } = event else {
                return;
            };
            let result = tree
                .remove_children(node)
                .map_err(row_tree_error)
                .and_then(|_| mount_row(tree, store, key, node))
                .and_then(|mut mount| {
                    if mount.tree_id() != tree.id() {
                        return Err(row_tree_error(TreeError::ForeignTree));
                    }
                    let attached = tree
                        .set_root_sizing(mount.root(), RootSizing::IntrinsicCrossFill { axis })
                        .and_then(|()| tree.append_child(node, mount.root()));
                    if let Err(error) = attached {
                        mount.unmount(tree, store);
                        return Err(row_tree_error(error));
                    }
                    Ok(mount)
                });
            match result {
                Ok(mount) => {
                    mounts.insert(node, mount);
                }
                Err(error) => {
                    let _ = tree.remove_subtree(node);
                    failure.get_or_insert(error);
                }
            }
        });
        self.mounts = mounts;
        if let Some(error) = failure {
            self.live.retain(|_, node| tree.kind(*node).is_some());
            return Err(error);
        }
        Ok(())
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
        let leaving = self.live.extract_if(|key, node| {
            tree.kind(*node).is_none() || self.incoming.remove(key).is_none()
        });
        self.spare.extend(leaving);
        self.spare.retain(|(key, node)| {
            let exists = tree.kind(*node).is_some();
            if !exists {
                change(tree, PoolChange::Remove { key, node: *node });
            }
            exists
        });
        tree.reset_interactive_subtrees(self.spare.iter().map(|(_, node)| *node));
        for (key, index) in self.incoming.drain() {
            self.ordered[index] = Some(key);
        }
        for key in self.ordered.drain(..).flatten() {
            let (previous, node) = match self.spare.pop() {
                Some((old, node)) => {
                    tree.rotate_semantic_ids(node);
                    (Some(old), node)
                }
                None => (None, tree.spawn(NodeKind::Box, NodeStyle::default())),
            };
            change(
                tree,
                PoolChange::Bind {
                    key: &key,
                    node,
                    previous: previous.as_ref(),
                },
            );
            self.live.insert(key, node);
        }
        for (key, node) in self.spare.drain(..) {
            change(tree, PoolChange::Remove { key: &key, node });
            let _ = tree.remove_subtree(node);
        }
    }
}

fn row_tree_error(error: TreeError) -> BlueprintError {
    BlueprintError::new(Default::default(), error.to_string())
}
