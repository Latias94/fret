//! Stable graph keys and host-supplied presentation data.

use std::collections::{BTreeMap, btree_map::Entry};

use fret_render::{Color, Rect};
use rustc_hash::FxHashSet;
use smallvec::SmallVec;
use smol_str::SmolStr;
use thiserror::Error;

macro_rules! graph_key {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(pub u64);
    };
}

graph_key!(GraphNodeId);
graph_key!(
    /// A key scoped to its owning node.
    PortId
);
graph_key!(EdgeId);
graph_key!(GroupId);

pub type GraphPoint = [f32; 2];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GraphSelectId {
    Node(GraphNodeId),
    Edge(EdgeId),
    Group(GroupId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PortRef {
    pub node: GraphNodeId,
    pub port: PortId,
}

impl PortRef {
    pub const fn new(node: GraphNodeId, port: PortId) -> Self {
        Self { node, port }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortDirection {
    Input,
    Output,
    Bidirectional,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortSide {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PortSlot {
    /// In world units relative to the node's top-left corner. The normal points out of the port.
    Local {
        offset: GraphPoint,
        normal: GraphPoint,
    },
    /// Fraction along the node side, measured from top or left.
    Anchored { side: PortSide, fraction: f32 },
}

#[derive(Debug, Clone, PartialEq)]
pub struct PortSpec {
    pub key: PortId,
    pub label: SmolStr,
    pub direction: PortDirection,
    pub type_tag: SmolStr,
    pub slot: PortSlot,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GraphNodeFlags {
    /// Pins the node in place, including when its group is dragged.
    pub locked: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GraphNode {
    pub id: GraphNodeId,
    pub title: SmolStr,
    pub position: GraphPoint,
    pub size: GraphPoint,
    pub ports: SmallVec<[PortSpec; 4]>,
    pub group: Option<GroupId>,
    pub collapsed: bool,
    pub flags: GraphNodeFlags,
}

impl GraphNode {
    pub fn new(
        id: GraphNodeId,
        title: impl Into<SmolStr>,
        position: GraphPoint,
        size: GraphPoint,
    ) -> Self {
        Self {
            id,
            title: title.into(),
            position,
            size,
            ports: SmallVec::new(),
            group: None,
            collapsed: false,
            flags: GraphNodeFlags::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EdgeStyle {
    pub color: Color,
    /// Stroke width in logical screen pixels, independent of zoom.
    pub width: f32,
    pub directed: bool,
}

impl Default for EdgeStyle {
    fn default() -> Self {
        Self {
            color: Color::from_srgb8(114, 153, 199, 255),
            width: 2.0,
            directed: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GraphEdge {
    pub id: EdgeId,
    pub from_node: GraphNodeId,
    pub from_port: PortId,
    pub to_node: GraphNodeId,
    pub to_port: PortId,
    pub label: SmolStr,
    pub style: EdgeStyle,
}

impl GraphEdge {
    pub fn new(id: EdgeId, from: PortRef, to: PortRef) -> Self {
        Self {
            id,
            from_node: from.node,
            from_port: from.port,
            to_node: to.node,
            to_port: to.port,
            label: SmolStr::default(),
            style: EdgeStyle::default(),
        }
    }

    pub fn from(&self) -> PortRef {
        PortRef::new(self.from_node, self.from_port)
    }

    pub fn to(&self) -> PortRef {
        PortRef::new(self.to_node, self.to_port)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct GraphGroup {
    pub id: GroupId,
    pub title: SmolStr,
    /// World bounds of the group content, before applying padding.
    pub rect: Rect,
    pub padding: f32,
    pub collapsed: bool,
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum GraphModelError {
    #[error("duplicate graph key {0:?}")]
    DuplicateKey(GraphSelectId),
    #[error("duplicate port {0:?}")]
    DuplicatePort(PortRef),
    #[error("missing port {0:?}")]
    MissingPort(PortRef),
    #[error("missing group {0:?}")]
    MissingGroup(GroupId),
    #[error("invalid bounds for {0:?}")]
    InvalidBounds(GraphSelectId),
    #[error("invalid slot for port {0:?}")]
    InvalidPortSlot(PortRef),
    #[error("invalid stroke style for edge {0:?}")]
    InvalidEdgeStyle(EdgeId),
}

/// A keyed view of a host document. Increasing keys define paint order within each layer.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GraphSnapshot {
    nodes: BTreeMap<GraphNodeId, GraphNode>,
    edges: BTreeMap<EdgeId, GraphEdge>,
    groups: BTreeMap<GroupId, GraphGroup>,
    pub(crate) selection_keys: Vec<GraphSelectId>,
}

impl GraphSnapshot {
    /// Checks keys, references and geometry once at ingestion. Connection policies belong to the host.
    pub fn new(
        nodes: impl IntoIterator<Item = GraphNode>,
        edges: impl IntoIterator<Item = GraphEdge>,
        groups: impl IntoIterator<Item = GraphGroup>,
    ) -> Result<Self, GraphModelError> {
        let mut snapshot = Self::default();
        for group in groups {
            let key = GraphSelectId::Group(group.id);
            if !valid_rect(group.rect)
                || !group.padding.is_finite()
                || group.padding < 0.0
                || !valid_rect(padded(group.rect, group.padding))
            {
                return Err(GraphModelError::InvalidBounds(key));
            }
            insert_unique(snapshot.groups.entry(group.id), group, key)?;
        }
        let mut seen_ports = FxHashSet::default();
        for node in nodes {
            let key = GraphSelectId::Node(node.id);
            if !valid_rect(node_bounds(node.position, node.size)) {
                return Err(GraphModelError::InvalidBounds(key));
            }
            if let Some(group) = node.group.filter(|id| !snapshot.groups.contains_key(id)) {
                return Err(GraphModelError::MissingGroup(group));
            }
            seen_ports.clear();
            for port in &node.ports {
                let reference = PortRef::new(node.id, port.key);
                if !seen_ports.insert(port.key) {
                    return Err(GraphModelError::DuplicatePort(reference));
                }
                if !valid_slot(port.slot, &node) {
                    return Err(GraphModelError::InvalidPortSlot(reference));
                }
            }
            insert_unique(snapshot.nodes.entry(node.id), node, key)?;
        }
        for edge in edges {
            snapshot.validate_edge(&edge)?;
            let key = GraphSelectId::Edge(edge.id);
            insert_unique(snapshot.edges.entry(edge.id), edge, key)?;
        }
        snapshot
            .selection_keys
            .extend(snapshot.nodes.keys().copied().map(GraphSelectId::Node));
        snapshot
            .selection_keys
            .extend(snapshot.edges.keys().copied().map(GraphSelectId::Edge));
        snapshot
            .selection_keys
            .extend(snapshot.groups.keys().copied().map(GraphSelectId::Group));
        Ok(snapshot)
    }

    pub fn nodes(&self) -> impl DoubleEndedIterator<Item = &GraphNode> + ExactSizeIterator {
        self.nodes.values()
    }

    pub fn edges(&self) -> impl DoubleEndedIterator<Item = &GraphEdge> + ExactSizeIterator {
        self.edges.values()
    }

    pub fn groups(&self) -> impl DoubleEndedIterator<Item = &GraphGroup> + ExactSizeIterator {
        self.groups.values()
    }

    pub fn node(&self, id: GraphNodeId) -> Option<&GraphNode> {
        self.nodes.get(&id)
    }

    pub fn edge(&self, id: EdgeId) -> Option<&GraphEdge> {
        self.edges.get(&id)
    }

    pub fn group(&self, id: GroupId) -> Option<&GraphGroup> {
        self.groups.get(&id)
    }

    pub fn port(&self, port: PortRef) -> Option<&PortSpec> {
        self.node(port.node)?
            .ports
            .iter()
            .find(|spec| spec.key == port.port)
    }

    pub fn contains(&self, key: GraphSelectId) -> bool {
        self.selection_keys.binary_search(&key).is_ok()
    }

    /// Adds or replaces a structurally valid edge with a host-assigned key.
    pub fn put_edge(&mut self, edge: GraphEdge) -> Result<Option<GraphEdge>, GraphModelError> {
        self.validate_edge(&edge)?;
        let key = GraphSelectId::Edge(edge.id);
        if let Err(index) = self.selection_keys.binary_search(&key) {
            self.selection_keys.insert(index, key);
        }
        Ok(self.edges.insert(edge.id, edge))
    }

    pub(crate) fn node_mut(&mut self, id: GraphNodeId) -> Option<&mut GraphNode> {
        self.nodes.get_mut(&id)
    }

    pub(crate) fn group_mut(&mut self, id: GroupId) -> Option<&mut GraphGroup> {
        self.groups.get_mut(&id)
    }

    fn validate_edge(&self, edge: &GraphEdge) -> Result<(), GraphModelError> {
        for port in [edge.from(), edge.to()] {
            if self.port(port).is_none() {
                return Err(GraphModelError::MissingPort(port));
            }
        }
        if !edge.style.width.is_finite()
            || edge.style.width <= 0.0
            || !edge.style.color.to_array().into_iter().all(f32::is_finite)
        {
            return Err(GraphModelError::InvalidEdgeStyle(edge.id));
        }
        Ok(())
    }
}

fn insert_unique<K: Ord, V>(
    entry: Entry<'_, K, V>,
    value: V,
    key: GraphSelectId,
) -> Result<(), GraphModelError> {
    match entry {
        Entry::Vacant(entry) => {
            entry.insert(value);
            Ok(())
        }
        Entry::Occupied(_) => Err(GraphModelError::DuplicateKey(key)),
    }
}

pub(crate) fn finite(point: GraphPoint) -> bool {
    point.into_iter().all(f32::is_finite)
}

pub(crate) fn node_bounds([x, y]: GraphPoint, [width, height]: GraphPoint) -> Rect {
    Rect::new(x, y, width, height)
}

pub(crate) fn valid_rect(rect: Rect) -> bool {
    rect.width > 0.0
        && rect.height > 0.0
        && [
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            rect.x + rect.width,
            rect.y + rect.height,
        ]
        .into_iter()
        .all(f32::is_finite)
}

pub(crate) fn padded(rect: Rect, padding: f32) -> Rect {
    Rect::new(
        rect.x - padding,
        rect.y - padding,
        rect.width + 2.0 * padding,
        rect.height + 2.0 * padding,
    )
}

fn valid_slot(slot: PortSlot, node: &GraphNode) -> bool {
    match slot {
        PortSlot::Local { offset, normal } => {
            finite(normal)
                && finite(std::array::from_fn(|axis| {
                    offset[axis] + node.position[axis]
                }))
        }
        PortSlot::Anchored { fraction, .. } => (0.0..=1.0).contains(&fraction),
    }
}

pub(crate) fn valid_node_position(node: &GraphNode, position: GraphPoint) -> bool {
    valid_node_bounds(node, node_bounds(position, node.size))
}

pub(crate) fn valid_node_bounds(node: &GraphNode, rect: Rect) -> bool {
    let position = [rect.x, rect.y];
    valid_rect(rect)
        && node.ports.iter().all(|port| match port.slot {
            PortSlot::Local { offset, .. } => {
                finite(std::array::from_fn(|axis| offset[axis] + position[axis]))
            }
            PortSlot::Anchored { .. } => true,
        })
}
