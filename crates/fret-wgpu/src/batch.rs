//! Overlap-aware ordering of primitives using a capacity-retaining bounds tree.

use fret_render::{BatchBreakCounts, BatchBreakReason, Rect};
use rustc_hash::FxHashMap;

const MAX_CHILDREN: usize = 12;
const MIN_CHILDREN: usize = MAX_CHILDREN.div_ceil(2);

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct Bounds {
    pub min: [f32; 2],
    pub max: [f32; 2],
}

impl Bounds {
    const EMPTY: Self = Self {
        min: [0.0; 2],
        max: [0.0; 2],
    };
    pub(crate) const UNBOUNDED: Self = Self {
        min: [f32::NEG_INFINITY; 2],
        max: [f32::INFINITY; 2],
    };

    pub fn from_rect(r: Rect) -> Self {
        Self {
            min: [r.x, r.y],
            max: [r.x + r.width, r.y + r.height],
        }
    }

    #[inline]
    pub fn intersection(self, other: Self) -> Self {
        if self.is_empty() || other.is_empty() {
            return Self::EMPTY;
        }
        Self {
            min: [self.min[0].max(other.min[0]), self.min[1].max(other.min[1])],
            max: [self.max[0].min(other.max[0]), self.max[1].min(other.max[1])],
        }
    }

    pub fn is_empty(self) -> bool {
        !(self.min[0] < self.max[0] && self.min[1] < self.max[1])
    }

    pub fn as_array(self) -> [f32; 4] {
        [self.min[0], self.min[1], self.max[0], self.max[1]]
    }

    pub fn as_rect(self) -> Rect {
        let [x, y, right, bottom] = self.as_array();
        Rect::new(x, y, right - x, bottom - y)
    }

    fn overlaps(self, other: Self) -> bool {
        // The tree only indexes and queries nonempty bounds.
        self.min[0] < other.max[0]
            && other.min[0] < self.max[0]
            && self.min[1] < other.max[1]
            && other.min[1] < self.max[1]
    }

    pub(crate) fn contains(self, other: Self) -> bool {
        self.min[0] <= other.min[0]
            && self.min[1] <= other.min[1]
            && self.max[0] >= other.max[0]
            && self.max[1] >= other.max[1]
    }

    pub(crate) fn union(self, other: Self) -> Self {
        match (self.is_empty(), other.is_empty()) {
            (true, true) => Self::EMPTY,
            (true, false) => other,
            (false, true) => self,
            (false, false) => Self {
                min: [self.min[0].min(other.min[0]), self.min[1].min(other.min[1])],
                max: [self.max[0].max(other.max[0]), self.max[1].max(other.max[1])],
            },
        }
    }

    fn metric_edges(self, axis: usize) -> [f64; 2] {
        // Saturate infinite edges for scoring while retaining them for coverage.
        [
            f64::from(self.min[axis].max(f32::MIN)),
            f64::from(self.max[axis].min(f32::MAX)),
        ]
    }

    fn span(self, axis: usize) -> f64 {
        let [min, max] = self.metric_edges(axis);
        max - min
    }

    fn half_perimeter(self) -> f64 {
        self.span(0) + self.span(1)
    }

    fn enlargement(self, other: Self) -> f64 {
        // Measuring each edge separately preserves growth along a short axis.
        let growth = |axis| {
            let [min, max] = self.metric_edges(axis);
            let [other_min, other_max] = other.metric_edges(axis);
            (min - other_min).max(0.0) + (other_max - max).max(0.0)
        };
        growth(0) + growth(1)
    }

    fn center(self, axis: usize) -> f64 {
        let [min, max] = self.metric_edges(axis);
        min.midpoint(max)
    }

    fn area(self) -> f64 {
        if self.is_empty() {
            0.0
        } else {
            self.span(0) * self.span(1)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Pipeline {
    SimpleQuad,
    Quad,
    GradientQuad,
    Sprite(u32),
    BgImage(u32),
    Glyph(u32),
    PrivateGlyph(u32),
    External(u32),
    Backdrop(u32),
    Custom(u32),
    Layer(u32),
    RenderSlot(u32),
}

impl Pipeline {
    fn binding_change(self, next: Self) -> BatchBreakReason {
        match (self, next) {
            (Self::Sprite(_), Self::Sprite(_))
            | (Self::BgImage(_), Self::BgImage(_))
            | (Self::Glyph(_) | Self::PrivateGlyph(_), Self::Glyph(_) | Self::PrivateGlyph(_))
            | (Self::External(_), Self::External(_)) => BatchBreakReason::TextureOrAtlasPage,
            _ => BatchBreakReason::PipelineKind,
        }
    }
}

/// A draw boundary and its clipped logical bounds, in GPU upload order.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct BatchBreak {
    /// Index of the first instance in the batch.
    pub instance_start: u32,
    /// Why this batch starts a new draw.
    pub reason: BatchBreakReason,
    /// Surface-local logical bounds covered by the batch after clipping.
    pub bounds: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    order: u32,
    transform: usize,
    scissor: u32,
    pipeline: Pipeline,
}

impl Key {
    fn after(mut self, prior: Option<Self>) -> Self {
        if let Some(prior) = prior {
            self.order = prior.order;
            self.order += u32::from(self < prior);
        }
        self
    }

    fn boundary_reason(self, next: Self) -> BatchBreakReason {
        if self.transform == next.transform && self.scissor != next.scissor {
            BatchBreakReason::HardwareScissor
        } else if self.order != next.order {
            BatchBreakReason::OverlapOrder
        } else if self.transform != next.transform {
            BatchBreakReason::TransformChange
        } else {
            self.pipeline.binding_change(next.pipeline)
        }
    }
}

#[derive(Debug)]
struct Node {
    bounds: Bounds,
    max_key: Key,
    child_count: u8,
    children: [u32; MAX_CHILDREN],
}

impl Node {
    fn branch(nodes: &[Self], children: &[u32]) -> Self {
        let first = &nodes[children[0] as usize];
        let mut bounds = first.bounds;
        let mut max_key = first.max_key;
        let mut max_position = 0;
        for (position, &child) in children.iter().enumerate().skip(1) {
            let child = &nodes[child as usize];
            bounds = bounds.union(child.bounds);
            if child.max_key > max_key {
                max_key = child.max_key;
                max_position = position;
            }
        }
        let mut ordered = [0; MAX_CHILDREN];
        ordered[..children.len()].copy_from_slice(children);
        ordered.swap(max_position, children.len() - 1);
        Self {
            bounds,
            max_key,
            child_count: children.len() as u8,
            children: ordered,
        }
    }

    fn children(&self) -> &[u32] {
        &self.children[..usize::from(self.child_count)]
    }

    fn is_leaf(&self) -> bool {
        self.child_count == 0
    }
}

/// Balanced R-tree over paint bounds. Branches put their greatest-key child last
/// so the LIFO search can find a pruning key early.
#[derive(Debug, Default)]
struct BoundsTree {
    nodes: Vec<Node>,
    root: Option<u32>,
    max_leaf: u32,
    search: Vec<u32>,
    baseline: Option<Key>,
    baseline_bounds: Bounds,
}

impl BoundsTree {
    fn clear(&mut self) {
        self.nodes.clear();
        self.root = None;
        self.search.clear();
        self.baseline = None;
    }

    fn max_overlap(&mut self, bounds: Bounds) -> Option<Key> {
        let mut best = self
            .baseline
            .filter(|_| bounds.overlaps(self.baseline_bounds));
        let Some(root) = self.root else {
            return best;
        };
        let max = &self.nodes[self.max_leaf as usize];
        if bounds.overlaps(max.bounds) {
            return best.max(Some(max.max_key));
        }
        if !bounds.overlaps(self.nodes[root as usize].bounds) {
            return best;
        }
        self.search.clear();
        self.search.push(root);
        while let Some(index) = self.search.pop() {
            let node = &self.nodes[index as usize];
            if best.is_some_and(|best| node.max_key <= best) {
                continue;
            }
            if node.is_leaf() {
                best = Some(node.max_key);
            } else {
                self.search
                    .extend(node.children().iter().copied().filter(|&index| {
                        let child = &self.nodes[index as usize];
                        best.is_none_or(|best| child.max_key > best)
                            && bounds.overlaps(child.bounds)
                    }));
            }
        }
        best
    }

    fn push_node(&mut self, node: Node) -> u32 {
        let index = self.nodes.len() as u32;
        self.nodes.push(node);
        index
    }

    fn insert(&mut self, bounds: Bounds, key: Key, opaque_cover: bool) -> Key {
        if bounds.is_empty() {
            return key;
        }
        if opaque_cover {
            let root = self.root.map(|index| &self.nodes[index as usize]);
            if root.is_none_or(|root| bounds.contains(root.bounds))
                && (self.baseline.is_none() || bounds.contains(self.baseline_bounds))
            {
                let key = key.after(self.baseline.max(root.map(|root| root.max_key)));
                // Every buried leaf overlaps the cover and has a key at most the cover's.
                // The spatial bound and key replace all leaves for future queries.
                self.clear();
                self.baseline = Some(key);
                self.baseline_bounds = bounds;
                return key;
            }
        }
        let key = key.after(self.max_overlap(bounds));
        let leaf = self.push_node(Node {
            bounds,
            max_key: key,
            child_count: 0,
            children: [0; MAX_CHILDREN],
        });
        let Some(root) = self.root else {
            self.root = Some(leaf);
            self.max_leaf = leaf;
            return key;
        };
        if key >= self.nodes[self.max_leaf as usize].max_key {
            self.max_leaf = leaf;
        }
        let sibling = if self.nodes[root as usize].is_leaf() {
            Some(leaf)
        } else {
            self.insert_into(root, leaf, bounds, key)
        };
        if let Some(sibling) = sibling {
            let branch = Node::branch(&self.nodes, &[root, sibling]);
            self.root = Some(self.push_node(branch));
        }
        key
    }

    fn insert_into(&mut self, branch: u32, leaf: u32, bounds: Bounds, key: Key) -> Option<u32> {
        let children = self.nodes[branch as usize].children();
        let count = children.len();
        let (added, position) = if self.nodes[children[0] as usize].is_leaf() {
            (Some(leaf), count)
        } else {
            let position = self.choose_subtree(children, bounds);
            let sibling = self.insert_into(children[position], leaf, bounds, key);
            (sibling, position)
        };
        if let Some(child) = added
            && count == MAX_CHILDREN
        {
            return Some(self.split_retaining_max_key(branch, child));
        }

        let node = &mut self.nodes[branch as usize];
        if let Some(child) = added {
            node.children[count] = child;
            node.child_count += 1;
        }
        node.bounds = node.bounds.union(bounds);
        let max_key_position = if key > node.max_key {
            node.max_key = key;
            position
        } else {
            count - 1
        };
        node.children
            .swap(max_key_position, usize::from(node.child_count) - 1);
        None
    }

    fn choose_subtree(&self, children: &[u32], bounds: Bounds) -> usize {
        let (position, _, _) = children
            .iter()
            .enumerate()
            .map(|(position, &index)| {
                let child = self.nodes[index as usize].bounds;
                (position, child.enlargement(bounds), child.half_perimeter())
            })
            .min_by(|&(_, a_growth, a_size), &(_, b_growth, b_size)| {
                a_growth
                    .total_cmp(&b_growth)
                    .then_with(|| a_size.total_cmp(&b_size))
            })
            .expect("branch has children");
        position
    }

    fn split_retaining_max_key(&mut self, branch: u32, added: u32) -> u32 {
        let mut children = [added; MAX_CHILDREN + 1];
        children[..MAX_CHILDREN].copy_from_slice(self.nodes[branch as usize].children());
        let mut centers = children.map(|index| {
            let bounds = self.nodes[index as usize].bounds;
            (index, [bounds.center(0), bounds.center(1)])
        });
        let mut best_children = children;
        let mut best_cut = MIN_CHILDREN;
        let mut best_score = None;
        let mut consider = |sorted: [u32; MAX_CHILDREN + 1]| {
            for cut in MIN_CHILDREN..=sorted.len() - MIN_CHILDREN {
                let (left, right) = sorted.split_at(cut);
                let left = self.enclose(left);
                let right = self.enclose(right);
                let perimeter = left.half_perimeter() + right.half_perimeter();
                let overlap = left.intersection(right).area();
                if best_score.is_none_or(|(best_perimeter, best_overlap)| {
                    perimeter
                        .total_cmp(&best_perimeter)
                        .then_with(|| overlap.total_cmp(&best_overlap))
                        .is_lt()
                }) {
                    best_score = Some((perimeter, overlap));
                    best_children = sorted;
                    best_cut = cut;
                }
            }
        };
        for axis in 0..2 {
            centers.sort_unstable_by(|&(a_index, a), &(b_index, b)| {
                a[axis]
                    .total_cmp(&b[axis])
                    .then_with(|| a[1 - axis].total_cmp(&b[1 - axis]))
                    .then_with(|| a_index.cmp(&b_index))
            });
            consider(centers.map(|(index, _)| index));

            // Edge order can separate different extents around a shared center.
            if centers.windows(2).any(|pair| pair[0].1 == pair[1].1) {
                for upper in [false, true] {
                    let mut edges = children.map(|index| {
                        let bounds = self.nodes[index as usize].bounds;
                        let edge = if upper { bounds.max } else { bounds.min };
                        (index, edge[axis])
                    });
                    edges.sort_unstable_by(|&(a_index, a), &(b_index, b)| {
                        a.total_cmp(&b).then_with(|| a_index.cmp(&b_index))
                    });
                    consider(edges.map(|(index, _)| index));
                }
            }
        }
        let (left, right) = best_children.split_at(best_cut);
        let left = Node::branch(&self.nodes, left);
        let right = Node::branch(&self.nodes, right);
        let (max_key_half, sibling) = if left.max_key >= right.max_key {
            (left, right)
        } else {
            (right, left)
        };
        self.nodes[branch as usize] = max_key_half;
        self.push_node(sibling)
    }

    fn enclose(&self, children: &[u32]) -> Bounds {
        children
            .iter()
            .map(|&index| self.nodes[index as usize].bounds)
            .reduce(Bounds::union)
            .expect("split group has children")
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Item {
    key: BatchKey,
    bounds: Bounds,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BatchKey {
    pub pipeline: Pipeline,
    /// Render target scope. Changes preserve paint order at the boundary.
    pub scope: u32,
    pub transform: usize,
    pub scissor: Option<[u32; 4]>,
    pub vertex_count: u32,
    pub barrier: bool,
    pub non_planar_transform: bool,
    pub opaque_cover: bool,
}

impl BatchKey {
    pub fn quad(pipeline: Pipeline, transform: usize) -> Self {
        Self {
            pipeline,
            scope: 0,
            transform,
            scissor: None,
            vertex_count: 4,
            barrier: matches!(
                pipeline,
                Pipeline::Backdrop(_) | Pipeline::Layer(_) | Pipeline::RenderSlot(_)
            ),
            non_planar_transform: false,
            opaque_cover: false,
        }
    }

    fn segment_break(self, next: Self) -> Option<BatchBreakReason> {
        if self.barrier || next.barrier || self.scope != next.scope {
            Some(BatchBreakReason::Barrier)
        } else if self.transform != next.transform
            && (self.non_planar_transform || next.non_planar_transform)
        {
            Some(BatchBreakReason::TransformChange)
        } else {
            None
        }
    }

    fn same_draw_state(self, next: Self) -> bool {
        self.transform == next.transform
            && self.scissor == next.scissor
            && self.pipeline == next.pipeline
            && self.vertex_count == next.vertex_count
    }

    fn ordering_key(self, scissor: u32) -> Key {
        Key {
            order: 0,
            transform: self.transform,
            scissor,
            pipeline: self.pipeline,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Batch {
    pub key: BatchKey,
    pub start: u32,
    pub end: u32,
    reason: Option<BatchBreakReason>,
}

/// Reuses CPU ordering metadata when only paint parameters changed.
#[derive(Debug, Default)]
pub(crate) struct Batcher {
    items: Vec<Item>,
    trace_bounds: Vec<(u32, Bounds)>,
    len: usize,
    changed: bool,
    tree: BoundsTree,
    scissors: FxHashMap<[u32; 4], u32>,
    keys: Vec<(Key, u32)>,
    pub permutation: Vec<u32>,
    pub batches: Vec<Batch>,
    pub breaks: BatchBreakCounts,
}

impl Batcher {
    pub fn invalidate(&mut self) {
        self.items.clear();
        self.trace_bounds.clear();
        self.permutation.clear();
        self.batches.clear();
        self.breaks = BatchBreakCounts::default();
    }

    pub fn begin(&mut self) {
        self.len = 0;
        self.changed = false;
        self.trace_bounds.clear();
    }

    #[inline]
    pub fn push(&mut self, mut key: BatchKey, bounds: Bounds) {
        key.barrier |= matches!(key.pipeline, Pipeline::Layer(_));
        let bounds = if bounds.is_empty() {
            Bounds::EMPTY
        } else {
            bounds
        };
        let item = Item { key, bounds };
        if let Some(prior) = self.items.get_mut(self.len) {
            if *prior != item {
                self.changed = true;
                *prior = item;
            }
        } else {
            self.items.push(item);
            self.changed = true;
        }
        self.len += 1;
    }

    pub fn push_with_visible_bounds(&mut self, key: BatchKey, ordering: Bounds, visible: Bounds) {
        if ordering != visible {
            self.trace_bounds.push((self.len as u32, visible));
        }
        self.push(key, ordering);
    }

    pub fn finish(&mut self) {
        if !self.changed && self.len == self.items.len() {
            return;
        }
        self.items.truncate(self.len);
        self.permutation.clear();
        self.batches.clear();
        self.breaks = BatchBreakCounts::default();
        let mut start = 0;
        let mut reason = None;
        while let Some(first) = self.items.get(start) {
            let mut end = start + 1;
            let mut next_reason = None;
            while let Some(next) = self.items.get(end) {
                next_reason = first.key.segment_break(next.key);
                if next_reason.is_some() {
                    break;
                }
                end += 1;
            }
            self.order_segment(start, end, reason);
            start = end;
            reason = next_reason;
        }
    }

    fn order_segment(&mut self, start: usize, end: usize, reason: Option<BatchBreakReason>) {
        let items = &self.items[start..end];
        let first = items[0].key;
        let batch_start = self.permutation.len() as u32;
        if items.iter().all(|item| first.same_draw_state(item.key)) {
            self.permutation.extend(start as u32..end as u32);
            self.start_batch(first, batch_start, reason);
            return;
        }

        self.tree.clear();
        self.scissors.clear();
        self.keys.clear();
        for (offset, item) in items.iter().enumerate() {
            let scissor = item.key.scissor.map_or(0, |rect| {
                let next = self.scissors.len() as u32 + 1;
                *self.scissors.entry(rect).or_insert(next)
            });
            let key = self.tree.insert(
                item.bounds,
                item.key.ordering_key(scissor),
                item.key.opaque_cover,
            );
            self.keys.push((key, (start + offset) as u32));
        }
        // Original indices break equal-key ties in paint order.
        self.keys.sort_unstable();
        for offset in 0..self.keys.len() {
            let (order, index) = self.keys[offset];
            let key = self.items[index as usize].key;
            let start = self.permutation.len() as u32;
            self.permutation.push(index);
            if let Some(last) = self.batches.last_mut()
                && last.key.same_draw_state(key)
                && last.end > batch_start
            {
                last.end += 1;
            } else {
                let reason = if offset == 0 {
                    reason
                } else {
                    Some(self.keys[offset - 1].0.boundary_reason(order))
                };
                self.start_batch(key, start, reason);
            }
        }
    }

    fn start_batch(&mut self, key: BatchKey, start: u32, reason: Option<BatchBreakReason>) {
        if let Some(reason) = reason {
            self.breaks.record(reason);
        }
        self.batches.push(Batch {
            key,
            start,
            end: self.permutation.len() as u32,
            reason,
        });
    }

    pub fn trace(&self) -> impl Iterator<Item = BatchBreak> + '_ {
        self.batches.iter().filter_map(|batch| {
            let reason = batch.reason?;
            let bounds = self.permutation[batch.start as usize..batch.end as usize]
                .iter()
                .map(|&index| {
                    self.trace_bounds
                        .binary_search_by_key(&index, |(index, _)| *index)
                        .map_or(self.items[index as usize].bounds, |entry| {
                            self.trace_bounds[entry].1
                        })
                })
                .reduce(Bounds::union)?;
            Some(BatchBreak {
                instance_start: batch.start,
                reason,
                bounds: Rect::new(
                    bounds.min[0],
                    bounds.min[1],
                    bounds.max[0] - bounds.min[0],
                    bounds.max[1] - bounds.min[1],
                ),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(x: f32) -> Bounds {
        Bounds::from_rect(Rect::new(x, 0.0, 8.0, 8.0))
    }

    impl BoundsTree {
        fn insert_pipeline(&mut self, bounds: Bounds, pipeline: Pipeline) -> Key {
            self.insert(bounds, BatchKey::quad(pipeline, 0).ordering_key(0), false)
        }
    }

    #[test]
    fn coalesces_disjoint_primitives_and_keeps_backdrop_and_material_barriers() {
        let mut batcher = Batcher::default();
        batcher.begin();
        for (pipeline, x) in [
            (Pipeline::Quad, 0.0),
            (Pipeline::Sprite(7), 0.0),
            (Pipeline::Quad, 20.0),
            (Pipeline::Backdrop(7), 120.0),
            (Pipeline::Sprite(7), 30.0),
            (Pipeline::Quad, 30.0),
            (Pipeline::Custom(1), 120.0),
            (Pipeline::Quad, 70.0),
        ] {
            let mut key = BatchKey::quad(pipeline, 0);
            key.barrier |= matches!(pipeline, Pipeline::Custom(_));
            batcher.push(key, bounds(x));
        }
        batcher.finish();
        assert_eq!(batcher.permutation, [0, 2, 1, 3, 4, 5, 6, 7]);
        assert_eq!(batcher.batches.len(), 7);
        assert_eq!(batcher.batches[0].end, 2);
    }

    #[test]
    fn coalesces_disjoint_external_textures_and_quads() {
        let mut batcher = Batcher::default();
        batcher.begin();
        for (pipeline, x) in [
            (Pipeline::Quad, 0.0),
            (Pipeline::External(7), 20.0),
            (Pipeline::Quad, 40.0),
            (Pipeline::External(7), 60.0),
            (Pipeline::Quad, 80.0),
            (Pipeline::External(9), 100.0),
        ] {
            batcher.push(BatchKey::quad(pipeline, 0), bounds(x));
        }
        batcher.finish();

        assert_eq!(batcher.permutation, [0, 2, 4, 1, 3, 5]);
        let batches: Vec<_> = batcher
            .batches
            .iter()
            .map(|batch| (batch.key.pipeline, batch.start..batch.end))
            .collect();
        assert_eq!(
            batches,
            [
                (Pipeline::Quad, 0..3),
                (Pipeline::External(7), 3..5),
                (Pipeline::External(9), 5..6),
            ]
        );
        assert_eq!(batcher.breaks.count(BatchBreakReason::Barrier), 0);
        assert_eq!(
            batcher.breaks.count(BatchBreakReason::TextureOrAtlasPage),
            1
        );
    }

    #[test]
    fn keeps_paint_order_where_external_textures_and_quads_overlap() {
        let mut batcher = Batcher::default();
        batcher.begin();
        for (pipeline, x) in [
            (Pipeline::External(7), 0.0),
            (Pipeline::Quad, 0.0),
            (Pipeline::External(7), 20.0),
            (Pipeline::Quad, 40.0),
            (Pipeline::External(7), 0.0),
        ] {
            batcher.push(BatchKey::quad(pipeline, 0), bounds(x));
        }
        batcher.finish();

        assert_eq!(batcher.permutation, [3, 0, 2, 1, 4]);
        assert_eq!(batcher.breaks.count(BatchBreakReason::OverlapOrder), 1);
    }

    #[test]
    fn layer_placeholders_and_scope_changes_split_batches() {
        let mut batcher = Batcher::default();
        let quad = BatchKey::quad(Pipeline::Quad, 0);
        assert_eq!(quad.scope, 0);
        let scoped_quad = BatchKey { scope: 1, ..quad };
        let layer = BatchKey::quad(Pipeline::Layer(1), 0);
        batcher.begin();
        for (key, x) in [
            (BatchKey::quad(Pipeline::Sprite(7), 0), 0.0),
            (layer, 20.0),
            (
                BatchKey {
                    barrier: false,
                    ..layer
                },
                20.0,
            ),
            (quad, 40.0),
            (scoped_quad, 60.0),
            (scoped_quad, 80.0),
            (quad, 100.0),
        ] {
            batcher.push(key, bounds(x));
        }
        batcher.finish();

        assert_eq!(batcher.permutation, [0, 1, 2, 3, 4, 5, 6]);
        let batches: Vec<_> = batcher
            .batches
            .iter()
            .map(|batch| (batch.key, batch.start..batch.end))
            .collect();
        assert_eq!(
            batches,
            [
                (BatchKey::quad(Pipeline::Sprite(7), 0), 0..1),
                (layer, 1..2),
                (layer, 2..3),
                (quad, 3..4),
                (scoped_quad, 4..6),
                (quad, 6..7),
            ]
        );
        assert_eq!(batcher.breaks.count(BatchBreakReason::Barrier), 5);
    }

    #[test]
    fn planar_rows_coalesce_transforms_scissors_and_simple_quads() {
        const ROWS: usize = 32;
        let first = BatchKey::quad(Pipeline::SimpleQuad, 0);
        let transformed = BatchKey::quad(Pipeline::Quad, 1);
        let material = BatchKey::quad(Pipeline::Custom(1), 0);
        let left_scissor = BatchKey {
            scissor: Some([0, 0, 256, 8]),
            ..material
        };
        let right_scissor = BatchKey {
            scissor: Some([0, 8, 256, 8]),
            ..material
        };
        let states = [first, transformed, left_scissor, right_scissor];
        let items = (0..ROWS).flat_map(|row| {
            states.into_iter().enumerate().map(move |(i, key)| {
                let bounds = Bounds::from_rect(Rect::new(
                    row as f32 * 8.0,
                    if i % 2 == 0 { 0.0 } else { 8.0 },
                    8.0,
                    8.0,
                ));
                Item { key, bounds }
            })
        });
        // Every adjacent pair changed transform or scissor in the old segmenter.
        let old_draws = 1 + items
            .clone()
            .zip(items.clone().skip(1))
            .filter(|(a, b)| a.key.transform != b.key.transform || a.key.scissor != b.key.scissor)
            .count();
        let mut batcher = Batcher::default();
        for item in items {
            batcher.push(item.key, item.bounds);
        }
        batcher.finish();

        assert_eq!((old_draws, batcher.batches.len()), (128, 4));
        assert_eq!(
            batcher
                .batches
                .iter()
                .map(|batch| batch.key)
                .collect::<Vec<_>>(),
            [first, left_scissor, transformed, right_scissor]
        );
        let mut ranks = [0; ROWS * 4];
        for (rank, &index) in batcher.permutation.iter().enumerate() {
            ranks[index as usize] = rank;
        }
        for row in 0..ROWS {
            assert!(ranks[row * 4] < ranks[row * 4 + 2]);
            assert!(ranks[row * 4 + 1] < ranks[row * 4 + 3]);
        }
        assert_eq!(batcher.breaks.count(BatchBreakReason::Barrier), 0);
        assert_eq!(batcher.breaks.count(BatchBreakReason::HardwareScissor), 1);
        assert_eq!(batcher.breaks.count(BatchBreakReason::TransformChange), 1);
        assert_eq!(batcher.breaks.count(BatchBreakReason::OverlapOrder), 1);
    }

    #[test]
    fn coplanar_transforms_sort_but_changes_to_3d_planes_keep_segments() {
        let flat = BatchKey::quad(Pipeline::SimpleQuad, 0);
        let moved = BatchKey::quad(Pipeline::Quad, 1);
        let mut batcher = Batcher::default();
        for (non_planar_transform, expected) in [(false, 2), (true, 3), (false, 2)] {
            batcher.begin();
            batcher.push(flat, bounds(0.0));
            batcher.push(
                BatchKey {
                    non_planar_transform,
                    ..moved
                },
                bounds(16.0),
            );
            batcher.push(flat, bounds(32.0));
            batcher.finish();
            assert_eq!(batcher.batches.len(), expected);
            if expected == 3 {
                assert_eq!(batcher.permutation, [0, 1, 2]);
                assert_eq!(batcher.breaks.count(BatchBreakReason::TransformChange), 2);
            } else {
                assert_eq!(batcher.permutation, [0, 2, 1]);
            }
        }
    }

    #[test]
    fn opaque_cover_replaces_tree_queries_without_changing_order_keys() {
        let mut tree = BoundsTree::default();
        let mut reference = BoundsTree::default();
        let mut insert = |tree: &mut BoundsTree, bounds, pipeline, cover| {
            let key = BatchKey::quad(pipeline, 0).ordering_key(0);
            let expected = reference.insert(bounds, key, false);
            let actual = tree.insert(bounds, key, cover);
            assert_eq!(actual, expected);
            actual
        };
        for index in 0..256 {
            insert(
                &mut tree,
                bounds(index as f32 * 4.0),
                Pipeline::Glyph(0),
                false,
            );
        }
        let capacity = tree.nodes.capacity();
        assert!(tree.nodes.len() > 256);

        let full = Bounds::from_rect(Rect::new(0.0, 0.0, 1030.0, 8.0));
        let cover = insert(&mut tree, full, Pipeline::SimpleQuad, true);
        assert_eq!(cover.order, 1);
        assert_eq!(tree.baseline, Some(cover));
        assert_eq!(tree.nodes.len(), 0);
        assert_eq!(tree.nodes.capacity(), capacity);
        assert_eq!(tree.max_overlap(bounds(1029.0)), Some(cover));
        assert_eq!(tree.max_overlap(bounds(1030.0)), None);

        let disjoint = insert(&mut tree, bounds(1032.0), Pipeline::Quad, false);
        assert_eq!(disjoint.order, 0);
        let partial = insert(&mut tree, full, Pipeline::Quad, true);
        assert_eq!(partial.order, 1);
        assert_eq!(tree.baseline, Some(cover));
        assert_eq!(tree.max_overlap(bounds(16.0)), Some(partial));
        let expanded = full.union(bounds(1032.0));
        let cover = insert(&mut tree, expanded, Pipeline::SimpleQuad, true);
        assert_eq!(cover.order, 2);
        assert_eq!(tree.baseline, Some(cover));
        assert_eq!(tree.nodes.len(), 0);

        tree.clear();
        assert_eq!(tree.max_overlap(full), None);
    }

    #[test]
    fn malformed_and_degenerate_bounds_have_no_coverage() {
        let cover = bounds(0.0);
        for empty in [
            Bounds {
                min: [f32::NAN, 2.0],
                max: [4.0, 6.0],
            },
            Bounds::from_rect(Rect::new(4.0, 2.0, -2.0, 4.0)),
            Bounds::from_rect(Rect::new(2.0, 2.0, 0.0, 4.0)),
        ] {
            assert!(empty.is_empty());
            assert!(empty.intersection(cover).is_empty());
            assert_eq!(empty.union(cover), cover);
            assert_eq!(cover.union(empty), cover);

            let mut tree = BoundsTree::default();
            tree.insert_pipeline(empty, Pipeline::Glyph(0));
            assert_eq!(tree.insert_pipeline(cover, Pipeline::Sprite(0)).order, 0);
            assert_eq!(tree.insert_pipeline(empty, Pipeline::Quad).order, 0);
            assert_eq!(tree.nodes.len(), 1);
        }
    }

    #[test]
    fn overflowed_rect_edges_preserve_overlap_with_finite_metrics() {
        let overflowed = Bounds::from_rect(Rect::new(f32::MAX / 2.0, f32::MIN, f32::MAX, f32::MAX));
        let cover = Bounds {
            min: [f32::MAX * 0.75, -8.0],
            max: [f32::MAX, 0.0],
        };
        assert_eq!(overflowed.intersection(cover), cover);
        assert!(overflowed.center(0).is_finite());
        assert!(overflowed.area().is_finite());
        assert!(overflowed.half_perimeter().is_finite());

        let wide = Bounds {
            min: [f32::MIN, 0.0],
            max: [f32::MAX, 1.0],
        };
        let taller = Bounds {
            max: [f32::MAX, 2.0],
            ..wide
        };
        assert_eq!(wide.enlargement(taller), 1.0);

        let mut tree = BoundsTree::default();
        tree.insert_pipeline(overflowed, Pipeline::Glyph(0));
        assert_eq!(tree.insert_pipeline(cover, Pipeline::Quad).order, 1);
    }

    #[test]
    fn huge_concentric_bounds_split_by_edges_and_preserve_overlap_order() {
        let concentric = |size: u16| {
            let radius = f32::from(size) * (f32::MAX / 512.0);
            Bounds {
                min: [-radius; 2],
                max: [radius; 2],
            }
        };
        let mut tree = BoundsTree::default();
        let mut inserted = Vec::new();
        let mut insert = |tree: &mut BoundsTree, size| {
            let index = inserted.len() as u32;
            let pipeline = if index.is_multiple_of(2) {
                Pipeline::Glyph(0)
            } else {
                Pipeline::Quad
            };
            let key = tree.insert_pipeline(concentric(size), pipeline);
            assert_eq!(key.order, index.div_ceil(2));
            inserted.push((size, key));
        };
        for size in [13, 1, 12, 2, 11, 3, 10, 4, 9, 5, 8, 6, 7] {
            insert(&mut tree, size);
        }

        let root = &tree.nodes[tree.root.unwrap() as usize];
        let smaller_half = root
            .children()
            .iter()
            .map(|&index| tree.nodes[index as usize].bounds.max[0])
            .min_by(f32::total_cmp);
        assert_eq!(smaller_half, Some(concentric(6).max[0]));

        for index in 0..256 {
            insert(&mut tree, 14 + (index * 73) % 256);
        }
        insert(&mut tree, 1);
        for size in (2..270).step_by(7) {
            let probe = Bounds {
                min: [concentric(size).max[0], -1.0],
                max: [f32::MAX, 1.0],
            };
            let expected = inserted
                .iter()
                .filter(|&&(prior, _)| prior > size)
                .map(|&(_, key)| key)
                .max();
            assert_eq!(tree.max_overlap(probe), expected);
        }
    }

    #[test]
    fn overlap_search_does_not_enqueue_disjoint_children() {
        let mut tree = BoundsTree::default();
        for index in 0..MAX_CHILDREN {
            tree.insert_pipeline(bounds(index as f32 * 16.0), Pipeline::Quad);
        }
        tree.search = Vec::with_capacity(1);
        let capacity = tree.search.capacity();
        assert_eq!(
            tree.max_overlap(bounds(0.0)),
            Some(BatchKey::quad(Pipeline::Quad, 0).ordering_key(0))
        );
        assert_eq!(tree.search.capacity(), capacity);
    }

    #[test]
    fn preserves_intersecting_pairs_after_branch_expansion_and_reuse() {
        let mut batcher = Batcher::default();
        let mut input = Vec::new();
        for i in 0..148 {
            let x = (i * 17 % 113) as f32;
            input.push((
                bounds(x),
                if i % 2 == 0 {
                    Pipeline::Quad
                } else {
                    Pipeline::Glyph(i % 3)
                },
            ));
        }
        for items in [&input[..], &input[..], &input[3..]] {
            batcher.begin();
            for &(bounds, pipeline) in items {
                batcher.push(BatchKey::quad(pipeline, 0), bounds);
            }
            batcher.finish();
            let mut ranks = vec![0; items.len()];
            for (rank, &item) in batcher.permutation.iter().enumerate() {
                ranks[item as usize] = rank;
            }
            for i in 0..items.len() {
                for j in i + 1..items.len() {
                    if items[i].0.overlaps(items[j].0) {
                        assert!(ranks[i] < ranks[j]);
                    }
                }
            }
        }
    }

    #[test]
    fn row_major_grid_keeps_leaves_at_a_bounded_depth_and_preserves_overlap_order() {
        const SIDE: usize = 100;
        let rebuild = |batcher: &mut Batcher, first_x: f32| {
            batcher.begin();
            for y in 0..SIDE {
                for x in 0..SIDE {
                    let left = if (x, y) == (0, 0) {
                        first_x
                    } else {
                        x as f32 * 10.0
                    };
                    let bounds = Bounds::from_rect(Rect::new(left, y as f32 * 10.0, 12.0, 12.0));
                    let pipeline = if (x + y).is_multiple_of(2) {
                        Pipeline::Glyph(0)
                    } else {
                        Pipeline::Quad
                    };
                    batcher.push(BatchKey::quad(pipeline, 0), bounds);
                }
            }
            batcher.finish();
        };
        let mut batcher = Batcher::default();
        rebuild(&mut batcher, 0.0);
        rebuild(&mut batcher, -32.0);
        assert_eq!(batcher.permutation.first(), Some(&1));
        #[cfg(not(target_arch = "wasm32"))]
        {
            let allocations = allocation_counter::measure(|| rebuild(&mut batcher, 0.0));
            assert_eq!(allocations.count_total, 0);
        }
        #[cfg(target_arch = "wasm32")]
        rebuild(&mut batcher, 0.0);

        let tree = &batcher.tree;
        let root = tree.root.unwrap();
        let mut stack = vec![(root, 1)];
        let mut height = 0;
        let mut min_depth = usize::MAX;
        let mut leaves = 0;
        while let Some((index, depth)) = stack.pop() {
            let node = &tree.nodes[index as usize];
            if node.is_leaf() {
                height = height.max(depth);
                min_depth = min_depth.min(depth);
                leaves += 1;
            } else {
                let children = node.children();
                let min_children = if index == root { 2 } else { MIN_CHILDREN };
                assert!((min_children..=MAX_CHILDREN).contains(&children.len()));
                let (&max_child, others) = children.split_last().unwrap();
                assert_eq!(tree.nodes[max_child as usize].max_key, node.max_key);
                assert!(
                    others
                        .iter()
                        .all(|&child| { tree.nodes[child as usize].max_key <= node.max_key })
                );
                stack.extend(children.iter().map(|&child| (child, depth + 1)));
            }
        }
        assert!(height <= 6, "grid R-tree height is {height}");
        assert_eq!(height, min_depth, "all leaves must have the same depth");
        assert_eq!(leaves, SIDE * SIDE);
        assert_eq!(batcher.permutation.len(), SIDE * SIDE);

        let mut ranks = vec![0; SIDE * SIDE];
        for (rank, &item) in batcher.permutation.iter().enumerate() {
            ranks[item as usize] = rank;
        }
        for y in 0..SIDE {
            for x in 0..SIDE {
                let rank = ranks[y * SIDE + x];
                if x > 0 {
                    assert!(ranks[y * SIDE + x - 1] < rank);
                }
                if y > 0 {
                    for prior_x in x.saturating_sub(1)..=(x + 1).min(SIDE - 1) {
                        assert!(ranks[(y - 1) * SIDE + prior_x] < rank);
                    }
                }
            }
        }
    }
}
