use serde::{Deserialize, Serialize};

use crate::{
    DockEdge, DockPlacement, Dockspace, HostWindowId, PointerClearance, PresentationTicket,
    SplitAxis, SurfaceId, WorkspaceLayout, next_generation,
};

/// Rectangle in caller-supplied container-local logical coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DockRect {
    pub origin: [f32; 2],
    pub size: [f32; 2],
}

impl DockRect {
    pub const fn new(origin: [f32; 2], size: [f32; 2]) -> Self {
        Self { origin, size }
    }

    fn valid(self) -> bool {
        (0..2).all(|axis| {
            let origin = self.origin[axis];
            let end = origin + self.size[axis];
            origin.is_finite() && end.is_finite() && end > origin
        })
    }

    /// Shrinks oversized bounds and moves them fully into the container.
    pub fn clamped(mut self, container: Self) -> Option<Self> {
        if !self.valid() || !container.valid() {
            return None;
        }
        for axis in 0..2 {
            self.size[axis] = self.size[axis].min(container.size[axis]);
            let start = container.origin[axis];
            let end = start + (container.size[axis] - self.size[axis]);
            self.origin[axis] = self.origin[axis].clamp(start, end);
        }
        self.valid().then_some(self)
    }

    fn contains(self, point: [f32; 2]) -> bool {
        self.valid()
            && (0..2).all(|axis| {
                point[axis] >= self.origin[axis]
                    && point[axis] <= self.origin[axis] + self.size[axis]
            })
    }

    fn distances(self, point: [f32; 2]) -> [f32; 4] {
        let [x, y] =
            std::array::from_fn(|axis| (point[axis] - self.origin[axis]) / self.size[axis]);
        [x, 1.0 - x, y, 1.0 - y]
    }

    fn edge_slice(mut self, edge: DockEdge, ratio: f32) -> Self {
        let axis = usize::from(matches!(edge, DockEdge::Top | DockEdge::Bottom));
        let extent = self.size[axis] * ratio;
        if matches!(edge, DockEdge::Right | DockEdge::Bottom) {
            self.origin[axis] += self.size[axis] - extent;
        }
        self.size[axis] = extent;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropTarget {
    CenterTab,
    Split(DockEdge),
    OuterEdge(DockEdge),
    Float,
}

const EDGES: [DockEdge; 4] = [
    DockEdge::Left,
    DockEdge::Right,
    DockEdge::Top,
    DockEdge::Bottom,
];
const OUTER_ZONE: f32 = 0.10;
const INNER_ZONE: f32 = 0.25;
const DEADBAND: f32 = 0.04;
const OUTER_RATIO: f32 = 0.25;
const INNER_RATIO: f32 = 0.5;

fn guide_edge(distances: [f32; 4], threshold: f32, previous: Option<DockEdge>) -> Option<DockEdge> {
    let mut nearest = 0;
    for index in 1..EDGES.len() {
        if distances[index] < distances[nearest] {
            nearest = index;
        }
    }
    if let Some(index) = EDGES.iter().position(|&edge| Some(edge) == previous)
        && distances[index] <= threshold + DEADBAND
        && distances[index] <= distances[nearest] + DEADBAND
    {
        return Some(EDGES[index]);
    }
    (distances[nearest] <= threshold).then_some(EDGES[nearest])
}

/// Resolves the root edge bands, five pane zones, or vacant space within the container.
/// Supply `previous` only for consecutive samples of the same viewport and pane.
pub fn resolve_drop_target(
    point: [f32; 2],
    container: DockRect,
    pane: Option<DockRect>,
    clearance: PointerClearance,
    previous: Option<DropTarget>,
) -> Option<DropTarget> {
    if clearance != PointerClearance::Unobstructed || !container.contains(point) {
        return None;
    }
    if pane.is_some_and(|pane| !pane.valid()) {
        return None;
    }
    let pane = pane.filter(|pane| pane.contains(point));
    let outer_threshold = match previous {
        Some(DropTarget::CenterTab | DropTarget::Split(_)) if pane.is_some() => {
            OUTER_ZONE - DEADBAND
        }
        Some(DropTarget::Float) if pane.is_none() => OUTER_ZONE - DEADBAND,
        _ => OUTER_ZONE,
    };
    let outer_edge = match previous {
        Some(DropTarget::OuterEdge(edge)) => Some(edge),
        _ => None,
    };
    if let Some(edge) = guide_edge(container.distances(point), outer_threshold, outer_edge) {
        return Some(DropTarget::OuterEdge(edge));
    }
    let Some(pane) = pane else {
        return Some(DropTarget::Float);
    };
    let threshold = if previous == Some(DropTarget::CenterTab) {
        INNER_ZONE - DEADBAND
    } else {
        INNER_ZONE
    };
    let split_edge = match previous {
        Some(DropTarget::Split(edge)) => Some(edge),
        _ => None,
    };
    Some(
        guide_edge(pane.distances(point), threshold, split_edge)
            .map_or(DropTarget::CenterTab, DropTarget::Split),
    )
}

/// The topmost eligible pane under the pointer, resolved by the caller's skin and hit testing.
/// The anchor must be a committed tab other than the one being dragged.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PaneHit {
    pub anchor: SurfaceId,
    pub bounds: DockRect,
}

impl WorkspaceLayout {
    /// Hits the topmost committed pane using split ratios and contained floating bounds.
    pub fn pane_hit(&self, bounds: DockRect, point: [f32; 2]) -> Option<PaneHit> {
        if !bounds.contains(point) {
            return None;
        }
        match self {
            Self::Tabs { active, surfaces } => Some(PaneHit {
                anchor: active.or_else(|| surfaces.first().copied())?,
                bounds,
            }),
            Self::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let axis = usize::from(*axis == SplitAxis::Vertical);
                let first_extent = bounds.size[axis] * ratio;
                let mut pane = bounds;
                let boundary = bounds.origin[axis] + first_extent;
                if point[axis] < boundary {
                    pane.size[axis] = first_extent;
                    first.pane_hit(pane, point)
                } else {
                    pane.origin[axis] = boundary;
                    pane.size[axis] -= first_extent;
                    second.pane_hit(pane, point)
                }
            }
            Self::ContainedFloating { docked, floating } => floating
                .iter()
                .rev()
                .find(|pane| pane.bounds.contains(point))
                .map_or_else(
                    || docked.pane_hit(bounds, point),
                    |pane| pane.layout.pane_hit(pane.bounds, point),
                ),
        }
    }
}

/// Geometry of one drag sample. `floating_bounds` is the proposed contained float preview.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DropViewport {
    pub window: HostWindowId,
    pub container: DockRect,
    pub pane: Option<PaneHit>,
    pub floating_bounds: DockRect,
}

/// Render as a pointer-transparent overlay. The generation stays fixed during one drag.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GhostPreview {
    pub target: Option<DropTarget>,
    pub bounds: Option<DockRect>,
    pub visible: bool,
    pub generation: u64,
}

#[derive(Debug)]
pub struct DragSession {
    surface: SurfaceId,
    source: HostWindowId,
    hover: Option<(HostWindowId, Option<SurfaceId>)>,
    ghost: GhostPreview,
}

impl DragSession {
    pub const fn surface(&self) -> SurfaceId {
        self.surface
    }

    pub const fn ghost(&self) -> &GhostPreview {
        &self.ghost
    }

    pub fn preview_window(&self) -> Option<HostWindowId> {
        self.hover.map(|(window, _)| window)
    }
}

impl Dockspace {
    pub fn drag_session(&self) -> Option<&DragSession> {
        self.drag.as_ref()
    }

    /// Starts a speculative drag. No pane, binding or focus state changes during hover.
    pub fn begin_drag(&mut self, surface: SurfaceId) -> bool {
        let Some(source) = self.window(surface) else {
            return false;
        };
        if self.drag.is_some() || !self.windows[&source].accepts_presentation() {
            return false;
        }
        let Some(generation) = next_generation() else {
            return false;
        };
        self.drag = Some(DragSession {
            surface,
            source,
            hover: None,
            ghost: GhostPreview {
                target: None,
                bounds: None,
                visible: false,
                generation,
            },
        });
        true
    }

    /// Clears the drag and its overlay, for example on Escape or loss of pointer capture.
    pub fn cancel_drag(&mut self) -> bool {
        self.drag.take().is_some()
    }

    /// Hides the preview when no native viewport is hit, retaining the current drag generation.
    pub fn clear_drag_hover(&mut self) {
        if let Some(drag) = &mut self.drag {
            drag.hover = None;
            drag.ghost.target = None;
            drag.ghost.bounds = None;
            drag.ghost.visible = false;
        }
    }

    pub fn hover_drag(
        &mut self,
        point: [f32; 2],
        viewport: DropViewport,
        clearance: PointerClearance,
    ) -> Option<&GhostPreview> {
        let drag = self.drag.as_ref()?;
        let preview = self.drag_preview(drag, point, viewport, clearance);
        let drag = self.drag.as_mut()?;
        drag.hover = preview.map(|_| (viewport.window, viewport.pane.map(|pane| pane.anchor)));
        drag.ghost.target = preview.map(|(target, _)| target);
        drag.ghost.bounds = preview.map(|(_, bounds)| bounds);
        drag.ghost.visible = preview.is_some();
        Some(&drag.ghost)
    }

    fn drag_preview(
        &self,
        drag: &DragSession,
        point: [f32; 2],
        viewport: DropViewport,
        clearance: PointerClearance,
    ) -> Option<(DropTarget, DockRect)> {
        match self.pointer_passthrough(drag.source)? {
            crate::PointerPassthrough::Disabled => {
                self.destination_window(viewport.window, clearance)
            }
            crate::PointerPassthrough::Enabled => {
                self.destination_window_through(drag.source, viewport.window, clearance)
            }
            _ => None,
        }?;
        if !self.windows[&drag.source].accepts_presentation()
            || !self.windows[&viewport.window].accepts_presentation()
        {
            return None;
        }
        let anchor = viewport.pane.map(|pane| pane.anchor);
        let previous = drag.hover.and_then(|(window, previous_anchor)| {
            let outer = matches!(drag.ghost.target, Some(DropTarget::OuterEdge(_)));
            (window == viewport.window && (previous_anchor == anchor || outer))
                .then_some(drag.ghost.target)
                .flatten()
        });
        let target = resolve_drop_target(
            point,
            viewport.container,
            viewport.pane.map(|pane| pane.bounds),
            clearance,
            previous,
        )?;
        let bounds = match target {
            DropTarget::CenterTab | DropTarget::Split(_) => {
                let pane = viewport.pane?;
                if self.window(pane.anchor) != Some(viewport.window) || pane.anchor == drag.surface
                {
                    return None;
                }
                match target {
                    DropTarget::Split(edge) => pane.bounds.edge_slice(edge, INNER_RATIO),
                    _ => pane.bounds,
                }
            }
            DropTarget::OuterEdge(edge) => {
                let docked = self.layout(viewport.window)?.docked_root();
                if matches!(docked, WorkspaceLayout::Tabs { surfaces, .. }
                    if surfaces.is_empty() || surfaces.as_slice() == [drag.surface])
                {
                    viewport.container
                } else {
                    viewport.container.edge_slice(edge, OUTER_RATIO)
                }
            }
            DropTarget::Float => viewport.floating_bounds.clamped(viewport.container)?,
        };
        Some((target, bounds))
    }

    /// Rechecks clearance and geometry at release, then reserves a presentation without moving the surface.
    #[must_use]
    pub fn drop_drag(
        &mut self,
        point: [f32; 2],
        viewport: DropViewport,
        clearance: PointerClearance,
    ) -> Option<PresentationTicket> {
        let drag = self.drag.take()?;
        let (target, bounds) = self.drag_preview(&drag, point, viewport, clearance)?;
        let placement = match target {
            DropTarget::CenterTab => DockPlacement::CenterTab {
                anchor: viewport.pane?.anchor,
            },
            DropTarget::Split(edge) => DockPlacement::Split {
                anchor: viewport.pane?.anchor,
                edge,
                ratio: INNER_RATIO,
            },
            DropTarget::OuterEdge(edge) => DockPlacement::OuterEdge {
                edge,
                ratio: OUTER_RATIO,
            },
            DropTarget::Float => DockPlacement::ContainedFloating {
                bounds,
                container: viewport.container,
            },
        };
        self.begin_presentation_at(drag.surface, viewport.window, placement)
    }

    /// Ends a drag by reserving a first frame in a fresh native destination chosen by the host.
    #[must_use]
    pub fn tear_out_drag(&mut self, target: HostWindowId) -> Option<PresentationTicket> {
        let drag = self.drag.take()?;
        if self.windows.contains_key(&target) {
            return None;
        }
        self.begin_presentation(drag.surface, target)
    }
}
