//! Immutable world geometry in, proposed node placements out.

use fret_render::Rect;
use rustc_hash::FxHashMap;

use crate::{
    GraphController, GraphEdge, GraphNode, GraphNodeId, GraphPoint,
    model::{node_bounds, valid_rect},
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GraphLayoutNode {
    pub id: GraphNodeId,
    pub bounds: Rect,
}

impl From<&GraphNode> for GraphLayoutNode {
    fn from(node: &GraphNode) -> Self {
        Self {
            id: node.id,
            bounds: node_bounds(node.position, node.size),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphLayoutEdge {
    pub from: GraphNodeId,
    pub to: GraphNodeId,
}

impl From<&GraphEdge> for GraphLayoutEdge {
    fn from(edge: &GraphEdge) -> Self {
        Self {
            from: edge.from_node,
            to: edge.to_node,
        }
    }
}

/// A pure layout pass over world-space cards and directed adjacency.
pub trait GraphLayoutSolver {
    /// Proposes top-left positions while preserving the nodes' keys and sizes.
    fn solve(
        &self,
        nodes: &[GraphLayoutNode],
        edges: &[GraphLayoutEdge],
    ) -> Option<Vec<GraphLayoutNode>>;
}

impl GraphController {
    /// Runs a solver on the displayed snapshot. The host decides which placements to apply.
    pub fn solve_layout(&self, solver: &dyn GraphLayoutSolver) -> Option<Vec<GraphLayoutNode>> {
        let nodes: Vec<_> = self.snapshot().nodes().map(GraphLayoutNode::from).collect();
        let edges: Vec<_> = self.snapshot().edges().map(GraphLayoutEdge::from).collect();
        solver.solve(&nodes, &edges)
    }
}

/// Left-to-right longest-path layering with stable key order within each column.
/// Strongly connected nodes share a layer. Edges outside the input subgraph are ignored.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayeredLayoutSolver {
    pub origin: GraphPoint,
    pub layer_gap: f32,
    pub node_gap: f32,
}

impl Default for LayeredLayoutSolver {
    fn default() -> Self {
        Self {
            origin: [0.0; 2],
            layer_gap: 64.0,
            node_gap: 24.0,
        }
    }
}

impl GraphLayoutSolver for LayeredLayoutSolver {
    /// Returns placements in node-key order. Invalid geometry, duplicate keys, or unrepresentable
    /// placements produce `None`.
    fn solve(
        &self,
        nodes: &[GraphLayoutNode],
        edges: &[GraphLayoutEdge],
    ) -> Option<Vec<GraphLayoutNode>> {
        if !self.origin.into_iter().all(f32::is_finite)
            || ![self.layer_gap, self.node_gap]
                .into_iter()
                .all(|gap| gap.is_finite() && gap >= 0.0)
        {
            return None;
        }
        if nodes.is_empty() {
            return Some(Vec::new());
        }
        let mut placed = nodes.to_vec();
        placed.sort_unstable_by_key(|node| node.id);
        let mut indices = FxHashMap::default();
        for (index, node) in placed.iter().enumerate() {
            if !valid_rect(node.bounds) || indices.insert(node.id, index).is_some() {
                return None;
            }
        }
        let mut outgoing = vec![Vec::new(); nodes.len()];
        let mut incoming = vec![Vec::new(); nodes.len()];
        for edge in edges {
            if let (Some(&from), Some(&to)) = (indices.get(&edge.from), indices.get(&edge.to))
                && from != to
            {
                outgoing[from].push(to);
                incoming[to].push(from);
            }
        }
        let ranks = component_ranks(&outgoing, &incoming);
        let mut layers = vec![Vec::new(); ranks.iter().copied().max()? + 1];
        for (index, rank) in ranks.into_iter().enumerate() {
            layers[rank].push(index);
        }

        let mut left = f64::from(self.origin[0]);
        for layer in layers {
            let column_x = round_up(left);
            let mut top = f64::from(self.origin[1]);
            let mut width = 0.0_f32;
            for index in layer {
                let bounds = &mut placed[index].bounds;
                bounds.x = column_x;
                bounds.y = round_up(top);
                if !valid_rect(*bounds) {
                    return None;
                }
                top = next_origin(bounds.y, bounds.height, self.node_gap);
                width = width.max(bounds.width);
            }
            left = next_origin(column_x, width, self.layer_gap);
        }
        Some(placed)
    }
}

fn round_up(position: f64) -> f32 {
    let rounded = position as f32;
    if f64::from(rounded) < position {
        rounded.next_up()
    } else {
        rounded
    }
}

fn next_origin(origin: f32, extent: f32, gap: f32) -> f64 {
    let origin = f64::from(origin);
    (origin + f64::from(extent) + f64::from(gap)).max(origin.next_up())
}

/// Reverse finish order visits the condensed graph from sources to sinks.
fn component_ranks(outgoing: &[Vec<usize>], incoming: &[Vec<usize>]) -> Vec<usize> {
    let mut visited = vec![false; outgoing.len()];
    let mut finish = Vec::with_capacity(outgoing.len());
    let mut stack = Vec::new();
    for root in 0..outgoing.len() {
        stack.push((root, false));
        while let Some((node, done)) = stack.pop() {
            if done {
                finish.push(node);
            } else if !std::mem::replace(&mut visited[node], true) {
                stack.push((node, true));
                stack.extend(outgoing[node].iter().map(|&next| (next, false)));
            }
        }
    }

    let mut ranks = vec![0; outgoing.len()];
    let mut components = vec![None; outgoing.len()];
    let mut pending = Vec::new();
    let mut members = Vec::new();
    for root in finish.into_iter().rev() {
        if components[root].is_some() {
            continue;
        }
        components[root] = Some(root);
        pending.push(root);
        let mut rank = 0;
        while let Some(node) = pending.pop() {
            members.push(node);
            for &parent in &incoming[node] {
                match components[parent] {
                    None => {
                        components[parent] = Some(root);
                        pending.push(parent);
                    }
                    Some(component) if component != root => rank = rank.max(ranks[parent] + 1),
                    Some(_) => {}
                }
            }
        }
        for member in members.drain(..) {
            ranks[member] = rank;
        }
    }
    ranks
}
