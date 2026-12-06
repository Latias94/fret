//! World geometry shared by paint, picking, and selection.

use std::collections::BTreeMap;

use fret_canvas::{
    ViewPanner, arrowhead_polygon, cubic_wire, hit_test_cubic, offset_bidirectional_cubic,
    self_loop_cubic,
};
use fret_render::Rect;
use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use crate::{
    EdgeId, GraphLodTier, GraphNodeId, GraphPoint, GraphSelectId, GraphSnapshot, GroupId, PortRef,
    PortSide, PortSlot, PortSpec,
    model::{GraphGroup, GraphNode, node_bounds, padded},
};

const HEADER_HEIGHT: f32 = 26.0;
const REVERSE_LANE_OFFSET: f32 = 12.0;
pub(crate) const FLATNESS_PX: f32 = 0.25;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PortAnchor {
    pub point: GraphPoint,
    /// World direction pointing out of the port.
    pub normal: GraphPoint,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WireGeometry {
    pub cubic: [GraphPoint; 4],
    /// Bounds of the control hull, including any outward loop or lane offset.
    pub bounds: Rect,
}

impl WireGeometry {
    pub fn screen_cubic(&self, view: &ViewPanner) -> [GraphPoint; 4] {
        self.cubic.map(|point| world_to_screen(view, point))
    }

    /// A screen-space arrow tip aligned to the final tangent, with pixel-sized geometry.
    pub fn arrowhead(&self, view: &ViewPanner, length: f32, width: f32) -> Option<[GraphPoint; 3]> {
        let [start, first, second, end] = self.cubic;
        let previous = [second, first, start]
            .into_iter()
            .find(|&point| point != end)?;
        let tangent = std::array::from_fn(|axis| end[axis] - previous[axis]);
        arrowhead_polygon(world_to_screen(view, end), tangent, length, width)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GraphHit {
    Port(PortRef),
    NodeHeader(GraphNodeId),
    NodeBody(GraphNodeId),
    Edge(EdgeId),
    Group(GroupId),
    #[default]
    Canvas,
}

impl GraphHit {
    pub fn selection(self) -> Option<GraphSelectId> {
        match self {
            Self::NodeHeader(id) | Self::NodeBody(id) => Some(GraphSelectId::Node(id)),
            Self::Edge(id) => Some(GraphSelectId::Edge(id)),
            Self::Group(id) => Some(GraphSelectId::Group(id)),
            Self::Port(_) | Self::Canvas => None,
        }
    }
}

/// Caches world-space cubics by edge key. Node and group rectangles derive from the snapshot.
#[derive(Debug, Default)]
pub struct GraphGeometry {
    wires: BTreeMap<EdgeId, WireGeometry>,
    incident: FxHashMap<GraphNodeId, SmallVec<[EdgeId; 4]>>,
    directions: FxHashMap<(GraphNodeId, GraphNodeId), usize>,
    dirty: FxHashSet<EdgeId>,
}

impl GraphGeometry {
    pub fn new(snapshot: &GraphSnapshot) -> Self {
        let mut geometry = Self::default();
        for edge in snapshot.edges() {
            *geometry
                .directions
                .entry((edge.from_node, edge.to_node))
                .or_default() += 1;
            geometry
                .incident
                .entry(edge.from_node)
                .or_default()
                .push(edge.id);
            if edge.to_node != edge.from_node {
                geometry
                    .incident
                    .entry(edge.to_node)
                    .or_default()
                    .push(edge.id);
            }
        }
        for edge in snapshot.edges() {
            if let Some(wire) = geometry.connection(snapshot, edge.from(), edge.to(), None) {
                geometry.wires.insert(edge.id, wire);
            }
        }
        geometry
    }

    pub fn wire(&self, id: EdgeId) -> Option<&WireGeometry> {
        self.wires.get(&id)
    }

    pub fn wires(&self) -> impl DoubleEndedIterator<Item = (EdgeId, &WireGeometry)> {
        self.wires.iter().map(|(&id, wire)| (id, wire))
    }

    pub fn content_bounds(&self, snapshot: &GraphSnapshot) -> Option<Rect> {
        let mut rects = snapshot
            .groups()
            .map(group_rect)
            .chain(
                snapshot
                    .nodes()
                    .filter(|node| node_visible(snapshot, node))
                    .map(node_rect),
            )
            .chain(self.wires.values().map(|wire| wire.bounds));
        let first = rects.next()?;
        rects.try_fold(first, Rect::bounding_union)
    }

    pub(crate) fn refresh_nodes(
        &mut self,
        snapshot: &GraphSnapshot,
        ids: impl IntoIterator<Item = GraphNodeId>,
    ) {
        for id in ids {
            if let Some(edges) = self.incident.get(&id) {
                self.dirty.extend(edges);
            }
        }
        let mut dirty = std::mem::take(&mut self.dirty);
        for id in dirty.drain() {
            if let Some(edge) = snapshot.edge(id)
                && let Some(wire) = self.connection(snapshot, edge.from(), edge.to(), None)
            {
                self.wires.insert(id, wire);
            } else {
                self.wires.remove(&id);
            }
        }
        self.dirty = dirty;
    }

    pub(crate) fn connection(
        &self,
        snapshot: &GraphSnapshot,
        from: PortRef,
        to: PortRef,
        replacing: Option<EdgeId>,
    ) -> Option<WireGeometry> {
        let [source, target] = [snapshot.node(from.node)?, snapshot.node(to.node)?];
        if !node_visible(snapshot, source) || !node_visible(snapshot, target) {
            return None;
        }
        let start = port_anchor(source, snapshot.port(from)?);
        let end = port_anchor(target, snapshot.port(to)?);
        let cubic = if from.node == to.node {
            loop_between(start, end, node_rect(source))
        } else {
            let mut cubic = cubic_wire(start.point, end.point, start.normal, end.normal, 0.5);
            let reverse = (to.node, from.node);
            let replacing_reverse = replacing
                .and_then(|id| snapshot.edge(id))
                .is_some_and(|edge| (edge.from_node, edge.to_node) == reverse);
            if self.directions.get(&reverse).copied().unwrap_or(0) > usize::from(replacing_reverse)
            {
                let [_, first, second, _] =
                    offset_bidirectional_cubic(cubic, REVERSE_LANE_OFFSET)[0];
                cubic[1] = first;
                cubic[2] = second;
            }
            cubic
        };
        let [[min_x, min_y], [max_x, max_y]] = cubic_bounds(cubic);
        Some(WireGeometry {
            cubic,
            bounds: Rect::new(min_x, min_y, max_x - min_x, max_y - min_y),
        })
    }

    pub(crate) fn hit_test(
        &self,
        snapshot: &GraphSnapshot,
        view: &ViewPanner,
        tier: GraphLodTier,
        screen: GraphPoint,
        port_radius: f32,
        wire_radius: f32,
    ) -> GraphHit {
        if tier.shows_ports()
            && let Some((port, _)) = nearby_ports(snapshot, view, screen, port_radius)
                .min_by(|left, right| left.1.total_cmp(&right.1))
        {
            return GraphHit::Port(port);
        }
        let [x, y] = screen_to_world(view, screen);
        for node in snapshot
            .nodes()
            .rev()
            .filter(|node| node_visible(snapshot, node))
        {
            if header_rect(node_rect(node)).contains(x, y) {
                return GraphHit::NodeHeader(node.id);
            }
            if node_rect(node).contains(x, y) {
                return GraphHit::NodeBody(node.id);
            }
        }
        let tolerance = world_length(view, FLATNESS_PX);
        // Pick the closest curve. Reverse paint order breaks ties at crossings.
        let edge = self
            .wires()
            .rev()
            .filter_map(|(id, wire)| {
                let width = snapshot.edge(id).map_or(0.0, |edge| edge.style.width);
                let radius = world_length(view, wire_radius.max(width * 0.5));
                if !padded(wire.bounds, radius).contains(x, y) {
                    return None;
                }
                hit_test_cubic(wire.cubic, [x, y], tolerance, radius).map(|hit| (id, hit.distance))
            })
            .min_by(|left, right| left.1.total_cmp(&right.1));
        if let Some((id, _)) = edge {
            return GraphHit::Edge(id);
        }
        snapshot
            .groups()
            .rev()
            .find(|group| group_rect(group).contains(x, y))
            .map_or(GraphHit::Canvas, |group| GraphHit::Group(group.id))
    }
}

pub fn world_to_screen(view: &ViewPanner, point: GraphPoint) -> GraphPoint {
    view.data_to_screen(point.map(f64::from))
        .map(|axis| axis as f32)
}

pub fn screen_to_world(view: &ViewPanner, point: GraphPoint) -> GraphPoint {
    view.screen_to_data(point.map(f64::from))
        .map(|axis| axis as f32)
}

pub fn screen_rect(view: &ViewPanner, world: Rect) -> Rect {
    let [x, y] = world_to_screen(view, [world.x, world.y]);
    let [right, bottom] = world_to_screen(view, [world.x + world.width, world.y + world.height]);
    Rect::new(x, y, right - x, bottom - y)
}

pub fn node_rect(node: &GraphNode) -> Rect {
    let rect = node_bounds(node.position, node.size);
    if node.collapsed {
        header_rect(rect)
    } else {
        rect
    }
}

pub fn header_rect(mut rect: Rect) -> Rect {
    rect.height = rect.height.min(HEADER_HEIGHT);
    rect
}

pub fn group_rect(group: &GraphGroup) -> Rect {
    let rect = padded(group.rect, group.padding);
    if group.collapsed {
        header_rect(rect)
    } else {
        rect
    }
}

pub fn port_anchor(node: &GraphNode, port: &PortSpec) -> PortAnchor {
    let rect = node_rect(node);
    let (offset, normal) = match port.slot {
        PortSlot::Local { mut offset, normal } => {
            if node.collapsed {
                offset[1] = offset[1].clamp(0.0, rect.height);
            }
            (offset, normal)
        }
        PortSlot::Anchored { side, fraction } => match side {
            PortSide::Left => ([0.0, rect.height * fraction], [-1.0, 0.0]),
            PortSide::Right => ([rect.width, rect.height * fraction], [1.0, 0.0]),
            PortSide::Top => ([rect.width * fraction, 0.0], [0.0, -1.0]),
            PortSide::Bottom => ([rect.width * fraction, rect.height], [0.0, 1.0]),
        },
    };
    PortAnchor {
        point: [rect.x + offset[0], rect.y + offset[1]],
        normal,
    }
}

pub(crate) fn node_visible(snapshot: &GraphSnapshot, node: &GraphNode) -> bool {
    !node
        .group
        .and_then(|id| snapshot.group(id))
        .is_some_and(|group| group.collapsed)
}

pub(crate) fn nearby_ports<'a>(
    snapshot: &'a GraphSnapshot,
    view: &'a ViewPanner,
    screen: GraphPoint,
    radius: f32,
) -> impl Iterator<Item = (PortRef, f32)> + 'a {
    let max_distance = radius * radius;
    snapshot
        .nodes()
        .rev()
        .filter(|node| !node.collapsed && node_visible(snapshot, node))
        .flat_map(move |node| {
            node.ports.iter().rev().filter_map(move |port| {
                let [x, y] = world_to_screen(view, port_anchor(node, port).point);
                let distance = (x - screen[0]).powi(2) + (y - screen[1]).powi(2);
                (distance <= max_distance).then_some((PortRef::new(node.id, port.key), distance))
            })
        })
}

pub(crate) fn world_length(view: &ViewPanner, pixels: f32) -> f32 {
    (f64::from(pixels) / view.zoom()) as f32
}

fn cubic_bounds(cubic: [GraphPoint; 4]) -> [GraphPoint; 2] {
    let mut min = cubic[0];
    let mut max = min;
    for point in &cubic[1..] {
        for axis in 0..2 {
            min[axis] = min[axis].min(point[axis]);
            max[axis] = max[axis].max(point[axis]);
        }
    }
    [min, max]
}

fn loop_between(start: PortAnchor, end: PortAnchor, rect: Rect) -> [GraphPoint; 4] {
    let radius = rect.width.max(rect.height) * 0.8 + 18.0;
    if start.point == end.point {
        return self_loop_cubic(start.point, start.normal, radius);
    }
    let center = std::array::from_fn(|axis| start.point[axis].midpoint(end.point[axis]));
    let [dx, dy] = std::array::from_fn(|axis| end.point[axis] - start.point[axis]);
    let mut normal = std::array::from_fn(|axis| start.normal[axis] + end.normal[axis]);
    if normal == [0.0; 2] {
        normal = if dx.abs() >= dy.abs() {
            [0.0, -1.0]
        } else {
            [1.0, 0.0]
        };
    }
    let [_, mut first, mut second, _] = self_loop_cubic(center, normal, radius);
    if (second[0] - first[0]) * dx + (second[1] - first[1]) * dy < 0.0 {
        std::mem::swap(&mut first, &mut second);
    }
    [start.point, first, second, end.point]
}
