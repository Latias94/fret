//! Graph edit intents and the host's connection policy seam.

use std::sync::Arc;

use fret_core::{EditPhase, TransactionId};
use fret_render::Rect;
use smol_str::SmolStr;
use thiserror::Error;

use crate::{
    EdgeId, GraphEdge, GraphNodeId, GraphPoint, GraphSnapshot, GroupId, PortId, PortRef,
    model::{padded, valid_node_position, valid_rect},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeEnd {
    From,
    To,
}

impl EdgeEnd {
    pub(crate) fn opposite(self) -> Self {
        match self {
            Self::From => Self::To,
            Self::To => Self::From,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EdgeDraft {
    pub from: PortRef,
    pub to: PortRef,
    /// During reconnect, hosts evaluate the proposal with this edge removed.
    pub replacing: Option<EdgeId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ConnectionRejectReason {
    #[error("incompatible port directions")]
    Direction,
    #[error("incompatible port types")]
    TypeMismatch,
    #[error("duplicate connection")]
    Duplicate,
    #[error("self-loop is unavailable")]
    SelfLoop,
    #[error("connection would introduce a cycle")]
    Cycle,
    #[error("{0}")]
    Host(SmolStr),
}

pub trait GraphValidator {
    fn can_connect(
        &self,
        snapshot: &GraphSnapshot,
        candidate: EdgeDraft,
    ) -> Result<(), ConnectionRejectReason>;
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodePosition {
    pub node: GraphNodeId,
    pub before: GraphPoint,
}

impl NodePosition {
    pub fn after(self, delta: GraphPoint) -> GraphPoint {
        translate(self.before, delta)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum GraphEdit {
    MoveNodes {
        nodes: Arc<[NodePosition]>,
        /// Cumulative world delta from Begin.
        delta: GraphPoint,
    },
    MoveGroup {
        group: GroupId,
        before: Rect,
        nodes: Arc<[NodePosition]>,
        /// Cumulative world delta for the group and its members.
        delta: GraphPoint,
    },
    Connect {
        fixed: PortRef,
        free_end: EdgeEnd,
        original: Option<GraphEdge>,
        candidate: Option<EdgeDraft>,
    },
    RemoveSelection {
        nodes: Vec<GraphNodeId>,
        /// Selected edges and every edge incident to a removed node, in key order.
        edges: Vec<EdgeId>,
    },
    DisconnectEdges(Vec<EdgeId>),
    InsertReroute {
        edge: EdgeId,
        position: GraphPoint,
    },
    SpliceNodeOnEdge {
        node: GraphNodeId,
        edge: EdgeId,
        in_port: PortId,
        out_port: PortId,
    },
    ResizeNode {
        node: GraphNodeId,
        before: Rect,
        after: Rect,
    },
    ResizeGroup {
        group: GroupId,
        before: Rect,
        after: Rect,
    },
    /// Ordered edits settled together, such as a move followed by a splice.
    Batch(Vec<GraphEdit>),
}

/// One sample of a gesture, delivered through `fret_core::TransactionSink`.
/// Begin and Live describe provisional changes. Commit atomically settles an edit
/// and Cancel releases it. The host retires a rejected Commit as a terminal sample.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphTransaction {
    pub id: TransactionId,
    pub phase: EditPhase,
    pub edit: GraphEdit,
}

#[derive(Debug)]
pub(crate) struct MoveBaseline {
    pub nodes: Arc<[NodePosition]>,
    pub group: Option<(GroupId, Rect)>,
    pub anchor: GraphPoint,
    pub bounds: Rect,
}

impl MoveBaseline {
    pub fn sample(
        &self,
        id: TransactionId,
        phase: EditPhase,
        delta: GraphPoint,
    ) -> GraphTransaction {
        let nodes = Arc::clone(&self.nodes);
        let edit = if let Some((group, before)) = self.group {
            GraphEdit::MoveGroup {
                group,
                before,
                nodes,
                delta,
            }
        } else {
            GraphEdit::MoveNodes { nodes, delta }
        };
        GraphTransaction { id, phase, edit }
    }

    pub fn changed(&self, delta: GraphPoint) -> bool {
        self.nodes
            .iter()
            .any(|node| node.after(delta) != node.before)
            || self
                .group
                .is_some_and(|(_, rect)| translated_rect(rect, delta) != rect)
    }

    pub fn can_project(&self, snapshot: &GraphSnapshot, delta: GraphPoint) -> bool {
        self.nodes.iter().all(|entry| {
            snapshot
                .node(entry.node)
                .is_some_and(|node| valid_node_position(node, entry.after(delta)))
        }) && self.group.is_none_or(|(id, before)| {
            let rect = translated_rect(before, delta);
            snapshot
                .group(id)
                .is_some_and(|group| valid_rect(rect) && valid_rect(padded(rect, group.padding)))
        })
    }

    pub fn project(&self, snapshot: &mut GraphSnapshot, delta: GraphPoint) {
        for entry in self.nodes.iter() {
            if let Some(node) = snapshot.node_mut(entry.node) {
                node.position = entry.after(delta);
            }
        }
        if let Some((id, before)) = self.group
            && let Some(group) = snapshot.group_mut(id)
        {
            group.rect = translated_rect(before, delta);
        }
    }
}

fn translate(point: GraphPoint, delta: GraphPoint) -> GraphPoint {
    std::array::from_fn(|axis| {
        if delta[axis] == 0.0 {
            point[axis]
        } else {
            point[axis] + delta[axis]
        }
    })
}

fn translated_rect(mut rect: Rect, delta: GraphPoint) -> Rect {
    [rect.x, rect.y] = translate([rect.x, rect.y], delta);
    rect
}
