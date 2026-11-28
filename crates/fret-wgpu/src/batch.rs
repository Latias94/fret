//! Overlap-aware ordering of primitives using a capacity-retaining bounds tree.

use fret_render::Rect;

const MAX_CHILDREN: usize = 12;
const MIN_CHILDREN: usize = MAX_CHILDREN.div_ceil(2);

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Bounds {
    pub min: [f32; 2],
    pub max: [f32; 2],
}

impl Bounds {
    pub fn from_rect(r: Rect) -> Self {
        Self {
            min: [r.x, r.y],
            max: [r.x + r.width, r.y + r.height],
        }
    }

    #[inline]
    pub fn intersection(self, other: Self) -> Self {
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

    fn overlaps(self, other: Self) -> bool {
        self.min[0] < other.max[0]
            && other.min[0] < self.max[0]
            && self.min[1] < other.max[1]
            && other.min[1] < self.max[1]
    }

    fn union(self, other: Self) -> Self {
        Self {
            min: [self.min[0].min(other.min[0]), self.min[1].min(other.min[1])],
            max: [self.max[0].max(other.max[0]), self.max[1].max(other.max[1])],
        }
    }

    fn half_perimeter(self) -> f32 {
        (self.max[0] - self.min[0]) + (self.max[1] - self.min[1])
    }

    fn center(self, axis: usize) -> f32 {
        self.min[axis].midpoint(self.max[axis])
    }

    fn area(self) -> f32 {
        if self.is_empty() {
            0.0
        } else {
            (self.max[0] - self.min[0]) * (self.max[1] - self.min[1])
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Pipeline {
    Quad,
    Sprite(u32),
    Glyph(u32),
    External(u32),
    Custom(u32),
}

impl Pipeline {
    fn binding_change(self, next: Self) -> BatchBreakReason {
        match (self, next) {
            (Self::Sprite(_), Self::Sprite(_)) | (Self::Glyph(_), Self::Glyph(_)) => {
                BatchBreakReason::TextureOrAtlasPage
            }
            _ => BatchBreakReason::PipelineKind,
        }
    }
}

/// Index into [`crate::FrameStats::batch_breaks`] and reason for an emitted draw boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum BatchBreakReason {
    PipelineKind,
    TextureOrAtlasPage,
    OverlapOrder,
    TransformChange,
    Barrier,
    HardwareScissor,
}

/// A draw boundary and the first instance in the new batch, in GPU upload order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchBreak {
    pub instance_start: u32,
    pub reason: BatchBreakReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    order: u32,
    pipeline: Pipeline,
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
}

impl BoundsTree {
    fn clear(&mut self) {
        self.nodes.clear();
        self.root = None;
        self.search.clear();
    }

    fn max_overlap(&mut self, bounds: Bounds) -> Option<Key> {
        let root = self.root?;
        let max = &self.nodes[self.max_leaf as usize];
        if bounds.overlaps(max.bounds) {
            return Some(max.max_key);
        }
        self.search.clear();
        self.search.push(root);
        let mut best = None;
        while let Some(index) = self.search.pop() {
            let node = &self.nodes[index as usize];
            if best.is_some_and(|best| node.max_key <= best) || !bounds.overlaps(node.bounds) {
                continue;
            }
            if node.is_leaf() {
                best = Some(node.max_key);
            } else {
                self.search.extend_from_slice(node.children());
            }
        }
        best
    }

    fn push_node(&mut self, node: Node) -> u32 {
        let index = self.nodes.len() as u32;
        self.nodes.push(node);
        index
    }

    fn insert(&mut self, bounds: Bounds, pipeline: Pipeline) -> Key {
        let order = self.max_overlap(bounds).map_or(0, |prior| {
            prior.order + u32::from(prior.pipeline > pipeline)
        });
        let key = Key { order, pipeline };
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
                let perimeter = child.half_perimeter();
                let enlargement = child.union(bounds).half_perimeter() - perimeter;
                (position, enlargement, perimeter)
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
        for axis in 0..2 {
            centers.sort_unstable_by(|&(_, a), &(_, b)| {
                a[axis]
                    .total_cmp(&b[axis])
                    .then_with(|| a[1 - axis].total_cmp(&b[1 - axis]))
            });
            let sorted = centers.map(|(index, _)| index);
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
    pub transform: usize,
    pub scissor: Option<[u32; 4]>,
    pub vertex_count: u32,
    pub barrier: bool,
}

impl BatchKey {
    pub fn quad(pipeline: Pipeline, transform: usize) -> Self {
        Self {
            pipeline,
            transform,
            scissor: None,
            vertex_count: 4,
            barrier: matches!(pipeline, Pipeline::External(_)),
        }
    }

    fn segment_break(self, next: Self) -> Option<BatchBreakReason> {
        use BatchBreakReason::{Barrier, HardwareScissor, TransformChange};

        if self.barrier || next.barrier {
            Some(Barrier)
        } else if self.transform != next.transform {
            Some(TransformChange)
        } else if self.scissor != next.scissor {
            Some(HardwareScissor)
        } else {
            None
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
    len: usize,
    changed: bool,
    tree: BoundsTree,
    keys: Vec<(Key, u32)>,
    pub permutation: Vec<u32>,
    pub batches: Vec<Batch>,
    pub breaks: [u32; 6],
}

impl Batcher {
    pub fn invalidate(&mut self) {
        self.items.clear();
        self.permutation.clear();
        self.batches.clear();
        self.breaks = [0; 6];
    }

    pub fn begin(&mut self) {
        self.len = 0;
        self.changed = false;
    }

    #[inline]
    pub fn push(&mut self, key: BatchKey, bounds: Bounds) {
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

    pub fn finish(&mut self) {
        if !self.changed && self.len == self.items.len() {
            return;
        }
        self.items.truncate(self.len);
        self.permutation.clear();
        self.batches.clear();
        self.breaks = [0; 6];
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
        if items.iter().all(|item| item.key.pipeline == first.pipeline) {
            self.permutation.extend(start as u32..end as u32);
            self.start_batch(first, batch_start, reason);
            return;
        }

        self.tree.clear();
        self.keys.clear();
        self.keys
            .extend(items.iter().enumerate().map(|(offset, item)| {
                (
                    self.tree.insert(item.bounds, item.key.pipeline),
                    (start + offset) as u32,
                )
            }));
        self.keys.sort_unstable();
        for offset in 0..self.keys.len() {
            let (order, index) = self.keys[offset];
            let key = self.items[index as usize].key;
            let start = self.permutation.len() as u32;
            self.permutation.push(index);
            if let Some(last) = self.batches.last_mut()
                && last.key.pipeline == key.pipeline
                && last.end > batch_start
            {
                last.end += 1;
            } else {
                let reason = if offset == 0 {
                    reason
                } else {
                    let previous = self.keys[offset - 1].0;
                    Some(if previous.order != order.order {
                        BatchBreakReason::OverlapOrder
                    } else {
                        previous.pipeline.binding_change(key.pipeline)
                    })
                };
                self.start_batch(key, start, reason);
            }
        }
    }

    fn start_batch(&mut self, key: BatchKey, start: u32, reason: Option<BatchBreakReason>) {
        if let Some(reason) = reason {
            self.breaks[reason as usize] += 1;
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
            Some(BatchBreak {
                instance_start: batch.start,
                reason: batch.reason?,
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

    #[test]
    fn coalesces_disjoint_primitives_and_keeps_texture_and_material_barriers() {
        let mut batcher = Batcher::default();
        batcher.begin();
        for (pipeline, x) in [
            (Pipeline::Quad, 0.0),
            (Pipeline::Sprite(7), 0.0),
            (Pipeline::Quad, 20.0),
            (Pipeline::External(7), 120.0),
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
