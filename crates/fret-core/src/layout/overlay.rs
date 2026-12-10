//! Portal overlay roots are laid out after their host and placed from settled geometry.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use rustc_hash::FxHashMap;

use crate::behaviors::{PlacementAlign, PlacementSide};
use crate::tree::release_column;
use crate::{NodeId, TreeError, UiTree};

/// Logical attachment of a portal to its anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnchorPlacement {
    /// Above the anchor at inline start.
    TopStart,
    /// Centered above the anchor.
    Top,
    /// Above the anchor at inline end.
    TopEnd,
    /// Below the anchor at inline start.
    BottomStart,
    /// Centered below the anchor.
    Bottom,
    /// Below the anchor at inline end.
    BottomEnd,
    /// On the anchor's inline-start side, aligned at block start.
    StartStart,
    /// Centered on the anchor's inline-start side.
    Start,
    /// On the anchor's inline-start side, aligned at block end.
    StartEnd,
    /// On the anchor's inline-end side, aligned at block start.
    EndStart,
    /// Centered on the anchor's inline-end side.
    End,
    /// On the anchor's inline-end side, aligned at block end.
    EndEnd,
}

impl AnchorPlacement {
    /// All placements in logical order, from block start through inline end.
    pub const ALL: [Self; 12] = [
        Self::TopStart,
        Self::Top,
        Self::TopEnd,
        Self::BottomStart,
        Self::Bottom,
        Self::BottomEnd,
        Self::StartStart,
        Self::Start,
        Self::StartEnd,
        Self::EndStart,
        Self::End,
        Self::EndEnd,
    ];

    /// Projects the logical side and alignment into physical edges.
    pub fn resolve_side_align(self, rtl: bool) -> (PlacementSide, PlacementAlign) {
        let (side, align) = self.logical_side_align();
        if !rtl {
            return (side, align);
        }
        match side {
            PlacementSide::Above | PlacementSide::Below => (side, align.mirrored()),
            PlacementSide::Left => (PlacementSide::Right, align),
            PlacementSide::Right => (PlacementSide::Left, align),
        }
    }

    /// Converts physical edges back to the equivalent logical placement.
    pub fn from_side_align(side: PlacementSide, align: PlacementAlign, rtl: bool) -> Self {
        use PlacementAlign::{Center, End, Start};
        use PlacementSide::{Above, Below, Left, Right};
        let (side, align) = match (side, rtl) {
            (Above | Below, true) => (side, align.mirrored()),
            (Left, true) => (Right, align),
            (Right, true) => (Left, align),
            (_, false) => (side, align),
        };
        match (side, align) {
            (Above, Start) => Self::TopStart,
            (Above, Center) => Self::Top,
            (Above, End) => Self::TopEnd,
            (Below, Start) => Self::BottomStart,
            (Below, Center) => Self::Bottom,
            (Below, End) => Self::BottomEnd,
            (Left, Start) => Self::StartStart,
            (Left, Center) => Self::Start,
            (Left, End) => Self::StartEnd,
            (Right, Start) => Self::EndStart,
            (Right, Center) => Self::End,
            (Right, End) => Self::EndEnd,
        }
    }

    /// The published alignment, independent of layout direction.
    pub fn logical_align(self) -> PlacementAlign {
        self.logical_side_align().1
    }

    fn logical_side_align(self) -> (PlacementSide, PlacementAlign) {
        use PlacementAlign::{Center, End, Start};
        use PlacementSide::{Above, Below, Left, Right};
        match self {
            Self::TopStart => (Above, Start),
            Self::Top => (Above, Center),
            Self::TopEnd => (Above, End),
            Self::BottomStart => (Below, Start),
            Self::Bottom => (Below, Center),
            Self::BottomEnd => (Below, End),
            Self::StartStart => (Left, Start),
            Self::Start => (Left, Center),
            Self::StartEnd => (Left, End),
            Self::EndStart => (Right, Start),
            Self::End => (Right, Center),
            Self::EndEnd => (Right, End),
        }
    }
}

/// Placement of a retained `@portal` root relative to an anchor on the same surface.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnchorPlacementSpec {
    /// Live target supplying the viewport-space anchor rectangle.
    pub target: NodeId,
    /// Preferred logical attachment.
    pub placement: AnchorPlacement,
    /// Pre-placement reference translation in logical `[inline, block]` viewport pixels.
    pub offset: [f32; 2],
    /// Use the opposite side when it has less primary-axis overflow.
    pub flip: bool,
    /// Slide the placed rectangle inside the viewport on both axes.
    pub clamp_to_viewport: bool,
}

pub(crate) type PlacementDependencies = [Option<NodeId>; 3];

#[derive(Debug, Default)]
pub(super) struct PlacementGraph {
    indices: FxHashMap<NodeId, usize>,
    nodes: Vec<PendingPlacement>,
    edges: Vec<Dependent>,
    ordered: Vec<usize>,
}

#[derive(Debug)]
struct PendingPlacement {
    root: NodeId,
    incoming: usize,
    first_dependent: Option<usize>,
}

#[derive(Debug)]
struct Dependent {
    index: usize,
    next: Option<usize>,
}

impl PlacementGraph {
    pub(super) fn insert(&mut self, root: NodeId) {
        self.indices.insert(root, self.nodes.len());
        self.nodes.push(PendingPlacement {
            root,
            incoming: 0,
            first_dependent: None,
        });
    }

    pub(super) fn order(
        &mut self,
        tree: &UiTree,
        proposed: Option<(NodeId, PlacementDependencies)>,
    ) {
        for index in 0..self.nodes.len() {
            let root = self.nodes[index].root;
            let dependencies = proposed.filter(|(node, _)| *node == root).map_or_else(
                || tree.layers.placement_dependencies(root),
                |(_, dependencies)| dependencies,
            );
            for target in dependencies.into_iter().flatten() {
                // The proposal establishes a routing boundary before its first commit.
                let dependency =
                    std::iter::successors(Some(target), |&id| tree.parent(id)).find(|&id| {
                        tree.layers.is_layer_root(id)
                            || proposed.is_some_and(|(root, _)| root == id)
                    });
                let Some(&dependency) = dependency.and_then(|node| self.indices.get(&node)) else {
                    continue;
                };
                self.edges.push(Dependent {
                    index,
                    next: self.nodes[dependency].first_dependent,
                });
                self.nodes[dependency].first_dependent = Some(self.edges.len() - 1);
                self.nodes[index].incoming += 1;
            }
        }
        self.ordered.extend(
            self.nodes
                .iter()
                .enumerate()
                .filter_map(|(i, node)| (node.incoming == 0).then_some(i)),
        );
        let mut cursor = 0;
        while let Some(&index) = self.ordered.get(cursor) {
            let mut dependent = self.nodes[index].first_dependent;
            while let Some(edge) = dependent.map(|edge| &self.edges[edge]) {
                let unresolved = &mut self.nodes[edge.index].incoming;
                *unresolved -= 1;
                if *unresolved == 0 {
                    self.ordered.push(edge.index);
                }
                dependent = edge.next;
            }
            cursor += 1;
        }
    }

    pub(super) fn ready(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.ordered.iter().map(|&index| self.nodes[index].root)
    }

    pub(super) fn unresolved(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.nodes
            .iter()
            .filter(|node| node.incoming != 0)
            .map(|node| node.root)
    }

    pub(super) fn clear(&mut self) {
        self.indices.clear();
        self.nodes.clear();
        self.edges.clear();
        self.ordered.clear();
    }

    pub(super) fn release_heap_columns(
        self,
        record: &mut dyn FnMut(&'static str, &mut dyn FnMut()),
    ) {
        release_column(record, "layout.placement.indices", self.indices);
        release_column(record, "layout.placement.nodes", self.nodes);
        release_column(record, "layout.placement.edges", self.edges);
        release_column(record, "layout.placement.ordered", self.ordered);
    }
}

pub(crate) fn normalize_anchor_offset(value: f32) -> f32 {
    super::node::solver_length(value, false)
}

impl UiTree {
    pub(crate) fn validate_placement_graph(
        &mut self,
        root: NodeId,
        dependencies: PlacementDependencies,
        evicted: &[NodeId],
    ) -> Result<(), TreeError> {
        let mut graph = std::mem::take(&mut self.layout.placement_graph);
        for layer in self.layers.paint_order() {
            if layer.root != root
                && !evicted.contains(&layer.root)
                && !self.layout.is_exiting(layer.root)
            {
                graph.insert(layer.root);
            }
        }
        graph.insert(root);
        graph.order(self, Some((root, dependencies)));
        let cyclic = graph.unresolved().next().is_some();
        graph.clear();
        self.layout.placement_graph = graph;
        if cyclic {
            Err(TreeError::InvalidLayer)
        } else {
            Ok(())
        }
    }
}
