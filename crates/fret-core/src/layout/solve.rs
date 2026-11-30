//! Adapts the retained mirror to Taffy's layout algorithms for the duration of one solve.

use std::iter::successors;

use slotmap::{Key, KeyData, SecondaryMap, SparseSecondaryMap};
use smallvec::SmallVec;
use taffy::prelude::Style;
use taffy::style::{CompactLength, LengthPercentageAuto};
use taffy::{
    Cache, CacheTree, DetailedGridInfo, DetailedLayoutInfo, Layout, LayoutContainingBlock,
    LayoutFlexboxContainer, LayoutGridContainer, LayoutInput, LayoutOutput, LayoutPartialTree,
    NodeId as TaffyId, RunMode, TraversePartialTree, compute_cached_layout, compute_flexbox_layout,
    compute_grid_layout, compute_hidden_layout, compute_oof_layout,
};

use super::{Direction, Display, Size, ViewportMetrics};
use crate::{NodeId, NodeStyle, semantics::A11yChange};

#[derive(Debug, Default)]
pub(super) struct LayoutNode {
    pub(super) direction: Option<Direction>,
    pub(super) parent: Option<NodeId>,
    pub(super) children: SmallVec<[NodeId; 4]>,
    pub(super) measured: Layout,
    pub(super) cache: Cache,
    details: Option<DetailedLayoutInfo>,
}

type Nodes = SecondaryMap<NodeId, LayoutNode>;
type Measure<'a> = dyn FnMut(LayoutInput, NodeId, &Style) -> LayoutOutput + 'a;

pub(super) struct Solve<'a> {
    pub(super) nodes: &'a mut Nodes,
    pub(super) styles: &'a SecondaryMap<NodeId, NodeStyle>,
    pub(super) viewport: ViewportMetrics,
    pub(super) root_direction: Direction,
    pub(super) capped: Option<(NodeId, Size<Option<f32>>)>,
    pub(super) fixed_root: Option<(NodeId, Size<f32>)>,
    pub(super) measure: &'a mut Measure<'a>,
    pub(super) a11y_dirty: &'a mut SparseSecondaryMap<NodeId, A11yChange>,
}

pub(super) fn taffy_id(id: NodeId) -> TaffyId {
    TaffyId::from(id.data().as_ffi())
}

fn node_id(id: TaffyId) -> NodeId {
    NodeId::from(KeyData::from_ffi(id.into()))
}

impl Solve<'_> {
    fn style(&self, id: TaffyId, grid: bool) -> Style {
        let id = node_id(id);
        let direction = self.nodes[id].direction.unwrap_or(self.root_direction);
        let (mut style, _) = self.styles[id].to_taffy(direction, self.viewport, grid);
        if let Some((_, size)) = self.fixed_root.filter(|(root, _)| *root == id) {
            style.min_size = size.map(LengthPercentageAuto::length);
            style.max_size = style.min_size;
            style.size = style.min_size.map(Into::into);
        }
        if let Some((_, size)) = self.capped.filter(|(root, _)| *root == id) {
            let constrain = |authored: LengthPercentageAuto, cap: Option<f32>| {
                cap.map_or(authored, |cap| {
                    let raw = authored.into_raw();
                    let resolved = match raw.tag() {
                        CompactLength::LENGTH_TAG => raw.value(),
                        CompactLength::PERCENT_TAG => raw.value() * cap,
                        _ => cap,
                    };
                    LengthPercentageAuto::length(resolved.min(cap))
                })
            };
            style.max_size = style.max_size.zip_map(size, constrain);
            style.min_size = style.min_size.zip_map(size, |min, cap| {
                if min.is_auto() {
                    min
                } else {
                    constrain(min, cap)
                }
            });
        }
        style
    }
}

impl TraversePartialTree for Solve<'_> {
    type ChildIter<'a>
        = std::iter::Map<std::iter::Copied<std::slice::Iter<'a, NodeId>>, fn(NodeId) -> TaffyId>
    where
        Self: 'a;

    fn child_ids(&self, id: TaffyId) -> Self::ChildIter<'_> {
        self.nodes[node_id(id)]
            .children
            .iter()
            .copied()
            .map(taffy_id)
    }

    fn child_count(&self, id: TaffyId) -> usize {
        self.nodes[node_id(id)].children.len()
    }

    fn get_child_id(&self, id: TaffyId, index: usize) -> TaffyId {
        taffy_id(self.nodes[node_id(id)].children[index])
    }
}

impl LayoutPartialTree for Solve<'_> {
    type CustomIdent = String;
    type CoreContainerStyle<'a>
        = Style
    where
        Self: 'a;

    fn get_core_container_style(&self, id: TaffyId) -> Style {
        self.style(id, false)
    }

    fn set_unrounded_layout(&mut self, id: TaffyId, layout: &Layout) {
        let id = node_id(id);
        let old = std::mem::replace(&mut self.nodes[id].measured, *layout);
        if (old.scrollable_overflow_rect != layout.scrollable_overflow_rect
            || old.scrollbar_size != layout.scrollbar_size)
            && self.styles[id].scrolls()
        {
            self.a11y_dirty
                .entry(id)
                .expect("live node")
                .or_insert(A11yChange::Transform);
        }
    }

    fn compute_child_layout(&mut self, id: TaffyId, input: LayoutInput) -> LayoutOutput {
        if input.run_mode == RunMode::PerformHiddenLayout {
            return compute_hidden_layout(self, id);
        }
        compute_cached_layout(self, id, input, |tree, id, input| {
            let node = node_id(id);
            let display = tree.styles[node].display;
            let mut result = match (display, tree.child_count(id) > 0) {
                (Display::None, _) => compute_hidden_layout(tree, id),
                (Display::Flex, true) => compute_flexbox_layout(tree, id, input),
                (Display::Grid, true) => compute_grid_layout(tree, id, input),
                _ => {
                    let style = tree.style(id, false);
                    (tree.measure)(input, node, &style)
                }
            };
            if input.run_mode == RunMode::PerformLayout {
                compute_oof_layout(tree, id, &mut result);
            }
            result
        })
    }
}

impl CacheTree for Solve<'_> {
    fn cache_get(&self, id: TaffyId, input: &LayoutInput) -> Option<LayoutOutput> {
        self.nodes[node_id(id)].cache.get(input)
    }

    fn cache_store(&mut self, id: TaffyId, input: &LayoutInput, output: LayoutOutput) {
        self.nodes[node_id(id)].cache.store(input, output);
    }

    fn cache_clear(&mut self, id: TaffyId) {
        self.nodes[node_id(id)].cache.clear();
    }
}

impl LayoutContainingBlock for Solve<'_> {
    type OofItemStyle<'a>
        = Style
    where
        Self: 'a;

    fn get_oof_item_style(&self, id: TaffyId) -> Style {
        self.style(id, false)
    }

    // Layout uses logical pixels. Taffy's separate rounding walk is not scheduled.
    fn clear_hoisted_children(&mut self, _: TaffyId) {}
    fn add_hoisted_children(&mut self, _: TaffyId, _: &[TaffyId]) {}

    fn get_detailed_layout_info(&self, id: TaffyId) -> &DetailedLayoutInfo {
        self.nodes[node_id(id)]
            .details
            .as_ref()
            .unwrap_or(&DetailedLayoutInfo::None)
    }
}

impl LayoutFlexboxContainer for Solve<'_> {
    type FlexboxContainerStyle<'a>
        = Style
    where
        Self: 'a;
    type FlexboxItemStyle<'a>
        = Style
    where
        Self: 'a;

    fn get_flexbox_container_style(&self, id: TaffyId) -> Style {
        self.style(id, false)
    }

    fn get_flexbox_child_style(&self, id: TaffyId) -> Style {
        self.style(id, false)
    }
}

impl LayoutGridContainer for Solve<'_> {
    type GridContainerStyle<'a>
        = Style
    where
        Self: 'a;
    type GridItemStyle<'a>
        = Style
    where
        Self: 'a;

    fn get_grid_container_style(&self, id: TaffyId) -> Style {
        self.style(id, true)
    }

    fn get_grid_child_style(&self, id: TaffyId) -> Style {
        self.style(id, false)
    }

    fn set_detailed_grid_info(&mut self, id: TaffyId, info: DetailedGridInfo) {
        self.nodes[node_id(id)].details = Some(DetailedLayoutInfo::Grid(Box::new(info)));
    }
}

pub(super) fn has_enclosing_solve(
    nodes: &Nodes,
    id: NodeId,
    candidates: &rustc_hash::FxHashSet<NodeId>,
) -> bool {
    successors(nodes[id].parent, |&parent| nodes[parent].parent)
        .any(|parent| candidates.contains(&parent))
}
