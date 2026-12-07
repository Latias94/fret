use fret_render::Rect;
use smallvec::SmallVec;

use crate::{
    GraphEdit, GraphNodeId, GraphPoint, GraphSelectId, GraphSnapshot, GroupId,
    geometry::{node_rect, node_visible},
    model::{finite, node_bounds, padded, valid_rect},
    transaction::MoveBaseline,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnapConfig {
    /// World units between grid lines. Zero disables grid snapping.
    pub grid_step: f32,
    pub snap_enabled: bool,
    /// Alignment magnet distance in logical screen pixels. Zero disables guides.
    pub guide_tolerance: f32,
}

impl Default for SnapConfig {
    fn default() -> Self {
        Self {
            grid_step: 16.0,
            snap_enabled: false,
            guide_tolerance: 5.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AlignmentGuide {
    /// Horizontal or vertical segment in world coordinates.
    pub segment: [GraphPoint; 2],
}

impl SnapConfig {
    pub(crate) fn valid(self) -> bool {
        [self.grid_step, self.guide_tolerance]
            .into_iter()
            .all(|value| value.is_finite() && value >= 0.0)
    }

    pub(crate) fn apply(
        self,
        snapshot: &GraphSnapshot,
        baseline: &MoveBaseline,
        raw: GraphPoint,
        zoom: f64,
    ) -> (GraphPoint, SmallVec<[AlignmentGuide; 2]>) {
        let mut guides = SmallVec::new();
        if !self.snap_enabled || !finite(raw) || raw == [0.0; 2] {
            return (raw, guides);
        }
        let mut delta = raw;
        if self.grid_step > 0.0 {
            let step = f64::from(self.grid_step);
            delta = std::array::from_fn(|axis| {
                let anchor = f64::from(baseline.anchor[axis]);
                let position = anchor + f64::from(raw[axis]);
                ((position / step).round() * step - anchor) as f32
            });
        }
        if self.guide_tolerance == 0.0 {
            return (delta, guides);
        }

        let moved = translate(baseline.bounds, raw);
        let tolerance = f64::from(self.guide_tolerance) / zoom;
        let moving = [anchors(moved, 0), anchors(moved, 1)];
        let mut best = [None::<(f32, f32, Rect)>; 2];
        for node in snapshot.nodes().filter(|node| node_visible(snapshot, node)) {
            if baseline
                .nodes
                .binary_search_by_key(&node.id, |entry| entry.node)
                .is_ok()
            {
                continue;
            }
            let fixed = node_rect(node);
            for axis in 0..2 {
                for (moving_index, from) in moving[axis].into_iter().enumerate() {
                    for (fixed_index, to) in anchors(fixed, axis).into_iter().enumerate() {
                        if (moving_index == 1) != (fixed_index == 1) {
                            continue;
                        }
                        let offset = to - from;
                        if f64::from(offset.abs()) <= tolerance
                            && best[axis].is_none_or(|(old, _, _)| offset.abs() < old.abs())
                        {
                            best[axis] = Some((offset, to, fixed));
                        }
                    }
                }
            }
        }
        for (axis, matched) in best.iter().enumerate() {
            if let Some((offset, _, _)) = matched {
                delta[axis] = raw[axis] + offset;
            }
        }
        let moved = translate(baseline.bounds, delta);
        for (axis, matched) in best.into_iter().enumerate() {
            if let Some((_, line, fixed)) = matched {
                let across = 1 - axis;
                let moving = anchors(moved, across);
                let fixed = anchors(fixed, across);
                let mut segment = [[line; 2]; 2];
                segment[0][across] = moving[0].min(fixed[0]);
                segment[1][across] = moving[2].max(fixed[2]);
                guides.push(AlignmentGuide { segment });
            }
        }
        (delta, guides)
    }
}

fn translate(rect: Rect, delta: GraphPoint) -> Rect {
    Rect::new(
        rect.x + delta[0],
        rect.y + delta[1],
        rect.width,
        rect.height,
    )
}

fn anchors(rect: Rect, axis: usize) -> [f32; 3] {
    let start = [rect.x, rect.y][axis];
    let end = start + [rect.width, rect.height][axis];
    [start, start.midpoint(end), end]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResizeTarget {
    Group(GroupId),
    Node(GraphNodeId),
}

impl ResizeTarget {
    pub(crate) fn from_selection(id: GraphSelectId) -> Option<Self> {
        match id {
            GraphSelectId::Node(node) => Some(Self::Node(node)),
            GraphSelectId::Group(group) => Some(Self::Group(group)),
            GraphSelectId::Edge(_) => None,
        }
    }

    pub(crate) fn bounds(self, snapshot: &GraphSnapshot) -> Option<(Rect, f32)> {
        match self {
            Self::Node(id) => {
                let node = snapshot.node(id)?;
                (!node.collapsed && !node.flags.locked && node_visible(snapshot, node))
                    .then(|| (node_rect(node), 0.0))
            }
            Self::Group(id) => {
                let group = snapshot.group(id)?;
                (!group.collapsed).then_some((group.rect, group.padding))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResizeHandle {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl ResizeHandle {
    pub(crate) const ALL: [Self; 8] = [
        Self::Left,
        Self::Right,
        Self::Top,
        Self::Bottom,
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
    ];

    fn axes(self) -> [usize; 2] {
        match self {
            Self::Left => [0, 1],
            Self::Right => [2, 1],
            Self::Top => [1, 0],
            Self::Bottom => [1, 2],
            Self::TopLeft => [0, 0],
            Self::TopRight => [2, 0],
            Self::BottomLeft => [0, 2],
            Self::BottomRight => [2, 2],
        }
    }

    pub(crate) fn position(self, rect: Rect) -> GraphPoint {
        let [horizontal, vertical] = self.axes();
        [anchors(rect, 0)[horizontal], anchors(rect, 1)[vertical]]
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResizeGrip {
    pub target: ResizeTarget,
    pub handle: ResizeHandle,
    /// Screen-space bounds of the grip.
    pub rect: Rect,
}

#[derive(Debug)]
pub(crate) struct ResizeBaseline {
    pub target: ResizeTarget,
    pub before: Rect,
    limit: Option<Rect>,
    children: Option<Rect>,
    padding: f32,
}

impl ResizeBaseline {
    pub fn new(snapshot: &GraphSnapshot, target: ResizeTarget) -> Option<Self> {
        let (before, padding) = target.bounds(snapshot)?;
        let (limit, children) = match target {
            ResizeTarget::Node(id) => (
                snapshot
                    .node(id)?
                    .group
                    .and_then(|id| snapshot.group(id))
                    .map(|group| group.rect),
                None,
            ),
            ResizeTarget::Group(id) => {
                let mut rects = snapshot
                    .nodes()
                    .filter(|node| node.group == Some(id))
                    .map(|node| node_bounds(node.position, node.size));
                let children = if let Some(first) = rects.next() {
                    Some(rects.try_fold(first, Rect::bounding_union)?)
                } else {
                    None
                };
                (None, children)
            }
        };
        Some(Self {
            target,
            before,
            limit,
            children,
            padding,
        })
    }

    pub fn resized(&self, handle: ResizeHandle, shift: [f64; 2]) -> Option<Rect> {
        let mut start = [self.before.x, self.before.y];
        let mut size = [self.before.width, self.before.height];
        for (axis, edge) in handle.axes().into_iter().enumerate() {
            if edge == 1 || shift[axis] == 0.0 {
                continue;
            }
            let first = f64::from(start[axis]);
            let last = first + f64::from(size[axis]);
            let minimum = f64::from(size[axis].min(24.0));
            let parent = self.limit.map(|rect| anchors(rect, axis));
            let children = self.children.map(|rect| anchors(rect, axis));
            let (from, to) = if edge == 0 {
                let lower = parent.map_or(f64::NEG_INFINITY, |extent| f64::from(extent[0]));
                let upper = children.map_or(last - minimum, |extent| {
                    (last - minimum).min(f64::from(extent[0]))
                });
                if lower > upper {
                    continue;
                }
                ((first + shift[axis]).clamp(lower, upper), last)
            } else {
                let lower = children.map_or(first + minimum, |extent| {
                    (first + minimum).max(f64::from(extent[2]))
                });
                let upper = parent.map_or(f64::INFINITY, |extent| f64::from(extent[2]));
                if lower > upper {
                    continue;
                }
                (first, (last + shift[axis]).clamp(lower, upper))
            };
            start[axis] = from as f32;
            size[axis] = (to - from) as f32;
        }
        let after = node_bounds(start, size);
        (valid_rect(after) && valid_rect(padded(after, self.padding))).then_some(after)
    }

    pub fn edit(&self, after: Rect) -> GraphEdit {
        let before = self.before;
        match self.target {
            ResizeTarget::Node(node) => GraphEdit::ResizeNode {
                node,
                before,
                after,
            },
            ResizeTarget::Group(group) => GraphEdit::ResizeGroup {
                group,
                before,
                after,
            },
        }
    }
}
