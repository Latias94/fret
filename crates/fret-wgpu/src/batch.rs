//! Overlap-aware ordering of primitives using a capacity-retaining bounds tree.

use fret_render::Rect;

const MAX_CHILDREN: usize = 12;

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
        self.min[0] >= self.max[0] || self.min[1] >= self.max[1]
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
        self.max[0] - self.min[0] + self.max[1] - self.min[1]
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
    fn is_barrier(self) -> bool {
        matches!(self, Self::External(_) | Self::Custom(_))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    order: u32,
    pipeline: Pipeline,
}

#[derive(Debug)]
struct Node {
    bounds: Bounds,
    key: Key,
    leaves: u32,
    child_count: u8,
    children: [u32; MAX_CHILDREN],
}

impl Node {
    fn children(&self) -> &[u32] {
        &self.children[..usize::from(self.child_count)]
    }

    fn is_leaf(&self) -> bool {
        self.child_count == 0
    }
}

/// R-tree over paint bounds. Each branch tracks its greatest ordering key for pruning.
/// Insertion follows the smallest enclosing perimeter, as in GPUI's bounds tree.
#[derive(Debug, Default)]
struct BoundsTree {
    nodes: Vec<Node>,
    root: Option<u32>,
    max_leaf: u32,
    search: Vec<u32>,
    path: Vec<u32>,
}

impl BoundsTree {
    fn clear(&mut self) {
        self.nodes.clear();
        self.root = None;
        self.search.clear();
        self.path.clear();
    }

    fn max_overlap(&mut self, bounds: Bounds) -> Option<Key> {
        let root = self.root?;
        let max = &self.nodes[self.max_leaf as usize];
        if bounds.overlaps(max.bounds) {
            return Some(max.key);
        }
        self.search.clear();
        self.search.push(root);
        let mut best = None;
        while let Some(index) = self.search.pop() {
            let node = &self.nodes[index as usize];
            if best.is_some_and(|best| node.key <= best) || !bounds.overlaps(node.bounds) {
                continue;
            }
            if node.is_leaf() {
                best = Some(node.key);
            } else {
                self.search.extend_from_slice(node.children());
            }
        }
        best
    }

    fn push_pair(&mut self, a: u32, b: u32) -> u32 {
        let lhs = &self.nodes[a as usize];
        let rhs = &self.nodes[b as usize];
        let mut children = [0; MAX_CHILDREN];
        children[..2].copy_from_slice(&[a, b]);
        let index = self.nodes.len() as u32;
        self.nodes.push(Node {
            bounds: lhs.bounds.union(rhs.bounds),
            key: lhs.key.max(rhs.key),
            leaves: lhs.leaves + rhs.leaves,
            child_count: 2,
            children,
        });
        index
    }

    fn insert(&mut self, bounds: Bounds, pipeline: Pipeline) -> Key {
        let order = self.max_overlap(bounds).map_or(0, |prior| {
            prior.order + u32::from(prior.pipeline > pipeline)
        });
        let key = Key { order, pipeline };
        let leaf = self.nodes.len() as u32;
        self.nodes.push(Node {
            bounds,
            key,
            leaves: 1,
            child_count: 0,
            children: [0; MAX_CHILDREN],
        });
        let Some(mut index) = self.root else {
            self.root = Some(leaf);
            self.max_leaf = leaf;
            return key;
        };
        if key >= self.nodes[self.max_leaf as usize].key {
            self.max_leaf = leaf;
        }
        if self.nodes[index as usize].is_leaf() {
            self.root = Some(self.push_pair(index, leaf));
            return key;
        }

        self.path.clear();
        loop {
            self.path.push(index);
            let node = &self.nodes[index as usize];
            let (position, &best) = node
                .children()
                .iter()
                .enumerate()
                .min_by(|a, b| {
                    let a = &self.nodes[*a.1 as usize];
                    let b = &self.nodes[*b.1 as usize];
                    a.bounds
                        .union(bounds)
                        .half_perimeter()
                        .total_cmp(&b.bounds.union(bounds).half_perimeter())
                        .then(a.leaves.cmp(&b.leaves))
                })
                .expect("branch has children");
            if self.nodes[best as usize].is_leaf() {
                let count = usize::from(node.child_count);
                if count < MAX_CHILDREN {
                    let node = &mut self.nodes[index as usize];
                    node.children[count] = leaf;
                    node.child_count += 1;
                } else {
                    let branch = self.push_pair(best, leaf);
                    self.nodes[index as usize].children[position] = branch;
                }
                break;
            }
            index = best;
        }
        for &branch in &self.path {
            let node = &mut self.nodes[branch as usize];
            node.bounds = node.bounds.union(bounds);
            node.key = node.key.max(key);
            node.leaves += 1;
        }
        key
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Item {
    pipeline: Pipeline,
    bounds: Bounds,
    transform: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Batch {
    pub pipeline: Pipeline,
    pub transform: usize,
    pub start: u32,
    pub end: u32,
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
}

impl Batcher {
    pub fn invalidate(&mut self) {
        self.items.clear();
        self.permutation.clear();
        self.batches.clear();
    }

    pub fn begin(&mut self) {
        self.len = 0;
        self.changed = false;
    }

    #[inline]
    pub fn push(&mut self, pipeline: Pipeline, bounds: Bounds, transform: usize) {
        let item = Item {
            pipeline,
            bounds,
            transform,
        };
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
        let mut start = 0;
        while let Some(first) = self.items.get(start) {
            let mut end = start + 1;
            if !first.pipeline.is_barrier() {
                while self.items.get(end).is_some_and(|other| {
                    !other.pipeline.is_barrier() && other.transform == first.transform
                }) {
                    end += 1;
                }
            }
            self.order_segment(start, end);
            start = end;
        }
    }

    fn order_segment(&mut self, start: usize, end: usize) {
        let items = &self.items[start..end];
        let pipeline = items[0].pipeline;
        let transform = items[0].transform;
        let batch_start = self.permutation.len() as u32;
        if items.iter().all(|item| item.pipeline == pipeline) {
            self.permutation.extend(start as u32..end as u32);
            self.batches.push(Batch {
                pipeline,
                transform,
                start: batch_start,
                end: self.permutation.len() as u32,
            });
            return;
        }

        self.tree.clear();
        self.keys.clear();
        self.keys
            .extend(items.iter().enumerate().map(|(offset, item)| {
                (
                    self.tree.insert(item.bounds, item.pipeline),
                    (start + offset) as u32,
                )
            }));
        self.keys.sort_unstable();
        for &(_, index) in &self.keys {
            let pipeline = self.items[index as usize].pipeline;
            let start = self.permutation.len() as u32;
            self.permutation.push(index);
            if let Some(last) = self.batches.last_mut()
                && last.pipeline == pipeline
                && last.end > batch_start
            {
                last.end += 1;
            } else {
                self.batches.push(Batch {
                    pipeline,
                    transform,
                    start,
                    end: start + 1,
                });
            }
        }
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
            batcher.push(pipeline, bounds(x), 0);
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
                batcher.push(pipeline, bounds, 0);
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
}
