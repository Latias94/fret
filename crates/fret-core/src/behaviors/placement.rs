use bitflags::bitflags;
use fret_render::Rect;

use super::{axis_overflow, finite, rect_axes};
use crate::{DirtyFlags, NodeId, PseudoState, UiTree};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlacementTarget {
    Anchor(NodeId),
    ViewportCenter,
    /// Vertically offset from the top of the logical viewport.
    ViewportTop(f32),
    /// Surface-local logical coordinates.
    Point([f32; 2]),
}

bitflags! {
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    pub struct PlacementSize: u8 {
        const MATCH_ANCHOR_WIDTH = 1 << 0;
        const MIN_ANCHOR_WIDTH = 1 << 1;
        const FIT_AVAILABLE_MAIN = 1 << 2;
        const FIT_AVAILABLE_CROSS = 1 << 3;
    }
}

impl PlacementSize {
    /// Reads whitespace- or comma-separated sizing flags from an authored layer.
    pub fn from_names(names: &str) -> Self {
        names
            .split(|ch: char| ch.is_ascii_whitespace() || ch == ',')
            .map(|mode| match mode {
                "match-anchor-width" => Self::MATCH_ANCHOR_WIDTH,
                "min-anchor-width" => Self::MIN_ANCHOR_WIDTH,
                "fit-available-main" => Self::FIT_AVAILABLE_MAIN,
                "fit-available-cross" => Self::FIT_AVAILABLE_CROSS,
                _ => Self::empty(),
            })
            .fold(Self::empty(), |flags, flag| flags | flag)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacedLayer {
    pub surface: NodeId,
    pub target: PlacementTarget,
    pub anchor_point: [f32; 2],
    pub side: PlacementSide,
    pub bounds: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PlacementConstraints {
    pub(crate) max: [Option<f32>; 2],
    pub(crate) width: Option<f32>,
}

impl PlacementConstraints {
    pub(crate) fn base(placement: Placement, viewport: Rect) -> Self {
        Self {
            max: placement.max_size(viewport),
            width: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlacementSide {
    Above,
    #[default]
    Below,
    Left,
    Right,
}

impl PlacementSide {
    fn axis(self) -> usize {
        usize::from(matches!(self, Self::Above | Self::Below))
    }

    fn before(self) -> bool {
        matches!(self, Self::Above | Self::Left)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlacementAlign {
    #[default]
    Start,
    Center,
    End,
}

bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct PlacementAdjustments: u8 {
        const FLIP_X = 1 << 0;
        const FLIP_Y = 1 << 1;
        const SLIDE_X = 1 << 2;
        const SLIDE_Y = 1 << 3;
        const RESIZE_X = 1 << 4;
        const RESIZE_Y = 1 << 5;
    }
}

/// Positions measured popup content relative to an anchor rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub side: PlacementSide,
    pub align: PlacementAlign,
    pub gap: f32,
    pub margin: f32,
    pub adjustments: PlacementAdjustments,
}

impl Default for Placement {
    fn default() -> Self {
        Self {
            side: PlacementSide::Below,
            align: PlacementAlign::Start,
            gap: 0.0,
            margin: 0.0,
            adjustments: PlacementAdjustments::all(),
        }
    }
}

impl Placement {
    fn inner_view(self, viewport: Rect) -> [[f32; 2]; 2] {
        rect_axes(viewport).map(|[start, extent]| {
            let extent = finite(extent).max(0.0);
            let margin = finite(self.margin).clamp(0.0, extent * 0.5);
            [finite(start) + margin, extent - 2.0 * margin]
        })
    }

    /// Returns the maximum width and height for an intrinsic popup in this viewport.
    pub fn max_size(self, viewport: Rect) -> [Option<f32>; 2] {
        let view = self.inner_view(viewport);
        let resize = [
            PlacementAdjustments::RESIZE_X,
            PlacementAdjustments::RESIZE_Y,
        ];
        std::array::from_fn(|axis| {
            self.adjustments
                .contains(resize[axis])
                .then_some(view[axis][1])
        })
    }
}

/// Flips, slides, and limits a measured popup in the viewport coordinate space.
pub fn compute_placement(
    anchor: Rect,
    size: [f32; 2],
    viewport: Rect,
    placement: Placement,
) -> (Rect, PlacementSide) {
    use PlacementAdjustments as A;
    use PlacementSide::*;
    let (axis, before, opposite) = match placement.side {
        Above => (1, true, Below),
        Below => (1, false, Above),
        Left => (0, true, Right),
        Right => (0, false, Left),
    };
    let cross = 1 - axis;
    let anchor = rect_axes(anchor).map(|[start, extent]| [finite(start), finite(extent).max(0.0)]);
    let view = placement.inner_view(viewport);
    let max_size = placement.max_size(viewport);
    let size: [f32; 2] = std::array::from_fn(|i| {
        finite(size[i])
            .max(0.0)
            .min(max_size[i].unwrap_or(f32::MAX))
    });
    let [start, extent] = anchor[axis];
    let gap = finite(placement.gap);
    let (near, far) = (start - size[axis] - gap, start + extent + gap);
    let (mut at, other) = if before { (near, far) } else { (far, near) };
    let (mut side, flags) = (placement.side, placement.adjustments);
    let overflow = |i, start| {
        axis_overflow(view[i], [start, size[i]])
            .into_iter()
            .sum::<f32>()
    };
    let flip = [A::FLIP_X, A::FLIP_Y];
    if flags.contains(flip[axis]) && overflow(axis, other) < overflow(axis, at) {
        (at, side) = (other, opposite);
    }
    let [start, extent] = anchor[cross];
    let excess = extent - size[cross];
    let align = match placement.align {
        PlacementAlign::Start => 0.0,
        PlacementAlign::Center => excess * 0.5,
        PlacementAlign::End => excess,
    };
    let (mut across, mirrored) = (start + align, start + excess - align);
    if flags.contains(flip[cross]) && overflow(cross, mirrored) < overflow(cross, across) {
        across = mirrored;
    }
    let slide = [A::SLIDE_X, A::SLIDE_Y];
    let [x, y] = std::array::from_fn(|i| {
        let wanted = if i == axis { at } else { across };
        let [lo, span] = view[i];
        if flags.contains(slide[i]) {
            wanted.clamp(lo, lo + (span - size[i]).max(0.0))
        } else {
            wanted
        }
    });
    (Rect::new(x, y, size[0], size[1]), side)
}

impl UiTree {
    /// Returns the last settled placement on the layer's owning surface.
    pub fn layer_placement(&self, root: NodeId) -> Option<PlacedLayer> {
        self.layers.open_layer(root)?.placed
    }

    pub(super) fn anchor_presents_on(&self, surface: NodeId, anchor: NodeId) -> bool {
        self.is_within(anchor, surface)
            || self.layers.surface(self.routed_root(anchor)) == Some(surface)
    }

    pub(crate) fn visible_anchor_bounds(&self, surface: NodeId, anchor: NodeId) -> Option<Rect> {
        if !self.anchor_presents_on(surface, anchor)
            || !self.is_available(anchor)
            || !self.is_available(surface)
        {
            return None;
        }
        self.visible_anchor_rect(
            anchor,
            self.bounds(anchor)?,
            self.placement_viewport(surface)?,
        )
    }

    pub(crate) fn placement_viewport(&self, surface: NodeId) -> Option<Rect> {
        self.layout_view(surface)
            .map(|metrics| Rect::new(0.0, 0.0, metrics.size[0], metrics.size[1]))
            .or_else(|| self.bounds(surface))
    }

    pub(crate) fn record_layer_measurement(
        &mut self,
        root: NodeId,
        natural: [f32; 2],
        constraints: PlacementConstraints,
    ) {
        if let Some(entry) = self.layers.open_layer_mut(root) {
            entry.measured = Some(natural);
            entry.constraints = Some(constraints);
        }
    }

    // Select the side using the initial size once, then constrain a single final solve.
    pub(crate) fn layer_fit(&self, root: NodeId) -> Option<(PlacedLayer, PlacementConstraints)> {
        let entry = self.layers.open_layer(root)?;
        let (target, rule) = entry.layer.position()?;
        let viewport = self.placement_viewport(entry.surface)?;
        let anchor = match target {
            PlacementTarget::Anchor(anchor) => self.visual_bounds(anchor)?,
            PlacementTarget::Point([x, y]) => Rect::new(x, y, 0.0, 0.0),
            PlacementTarget::ViewportCenter => Rect::new(
                viewport.x + viewport.width * 0.5,
                viewport.y + viewport.height * 0.5,
                0.0,
                0.0,
            ),
            PlacementTarget::ViewportTop(top) => Rect::new(
                viewport.x + viewport.width * 0.5,
                viewport.y + top,
                0.0,
                0.0,
            ),
        };
        let bounds = self.bounds(root)?;
        let natural = entry.measured.unwrap_or([bounds.width, bounds.height]);
        let side = if matches!(
            target,
            PlacementTarget::ViewportCenter | PlacementTarget::ViewportTop(_)
        ) {
            PlacementSide::Below
        } else {
            compute_placement(anchor, natural, viewport, rule).1
        };
        let inner = rule.inner_view(viewport);
        let mut fit = PlacementConstraints::base(rule, viewport);
        let size = entry.layer.placement_size;
        let main = side.axis();
        let cross = 1 - main;
        let axes = rect_axes(anchor);
        if size.contains(PlacementSize::FIT_AVAILABLE_MAIN) {
            let [start, span] = inner[main];
            let [anchor_start, anchor_span] = axes[main];
            let available = match target {
                PlacementTarget::ViewportCenter => span,
                PlacementTarget::ViewportTop(_) => start + span - anchor_start.max(start),
                _ if side.before() => anchor_start - start - finite(rule.gap),
                _ => start + span - anchor_start - anchor_span - finite(rule.gap),
            };
            fit.max[main] = Some(available.clamp(0.0, span));
        }
        if size.contains(PlacementSize::FIT_AVAILABLE_CROSS) {
            fit.max[cross] = Some(inner[cross][1]);
        }
        if matches!(target, PlacementTarget::Anchor(_)) {
            if size.contains(PlacementSize::MATCH_ANCHOR_WIDTH)
                || size.contains(PlacementSize::MIN_ANCHOR_WIDTH) && natural[0] < anchor.width
            {
                fit.width = Some(anchor.width);
            }
            if let Some(width) = &mut fit.width {
                *width = width.min(fit.max[0].unwrap_or(f32::MAX)).max(0.0);
            }
        }
        let anchor_point = if matches!(target, PlacementTarget::Anchor(_)) {
            let mut point = [anchor.x, anchor.y];
            point[main] += if side.before() { 0.0 } else { axes[main][1] };
            point[cross] += axes[cross][1]
                * match rule.align {
                    PlacementAlign::Start => 0.0,
                    PlacementAlign::Center => 0.5,
                    PlacementAlign::End => 1.0,
                };
            point
        } else {
            [anchor.x, anchor.y]
        };
        let mut placed = PlacedLayer {
            surface: entry.surface,
            target,
            anchor_point,
            side,
            bounds: anchor,
        };
        placed.bounds = placed.place([bounds.width, bounds.height], viewport, rule);
        Some((placed, fit))
    }

    pub(crate) fn layer_needs_fit(&self, root: NodeId, constraints: PlacementConstraints) -> bool {
        self.layers.open_layer(root).is_some_and(|entry| {
            entry
                .constraints
                .is_some_and(|previous| previous != constraints)
        })
    }

    pub(crate) fn publish_layer_fit(
        &mut self,
        root: NodeId,
        mut placed: PlacedLayer,
        constraints: PlacementConstraints,
    ) {
        let Some(entry) = self.layers.open_layer_mut(root) else {
            return;
        };
        let new = entry.placed.is_none();
        let Some((_, rule)) = entry.layer.position() else {
            return;
        };
        let Some(viewport) = self.placement_viewport(placed.surface) else {
            return;
        };
        let Some(bounds) = self.bounds(root) else {
            return;
        };
        if let PlacementTarget::Anchor(anchor) = placed.target {
            let Some(anchor) = self.visual_bounds(anchor) else {
                return;
            };
            placed.bounds = anchor;
        }
        placed.bounds = placed.place([bounds.width, bounds.height], viewport, rule);
        let Some(entry) = self.layers.open_layer_mut(root) else {
            return;
        };
        entry.placed = Some(placed);
        entry.constraints = Some(constraints);
        self.set_layer_offset(
            root,
            [placed.bounds.x - bounds.x, placed.bounds.y - bounds.y],
        );
        if new {
            self.start_deferred_animation(root);
        }
    }

    pub(crate) fn refresh_layer_placements(&mut self) {
        self.retire_detached_layers(None);
        for index in 0..self.layers.len() {
            let (_, layer) = self.layers.entry(index);
            let root = layer.root;
            if let Some((placed, constraints)) = self.layer_fit(root) {
                let entry = self.layers.open_layer(root).expect("open layer");
                if self.layer_needs_fit(root, constraints) {
                    self.mark_dirty(root, DirtyFlags::LAYOUT);
                } else if entry.measured.is_some() {
                    self.publish_layer_fit(root, placed, constraints);
                }
            }
        }
    }

    /// Reports whether an open layer is still waiting for its initial geometry.
    pub fn layer_waiting_for_placement(&self, root: NodeId) -> bool {
        self.layers.open_layer(root).is_some_and(|entry| {
            entry.layer.position().is_some()
                && entry.placed.is_none()
                && !self.pseudo_state(root).contains(PseudoState::EXITING)
        })
    }
}

impl PlacedLayer {
    fn place(self, size: [f32; 2], viewport: Rect, mut rule: Placement) -> Rect {
        if matches!(
            self.target,
            PlacementTarget::Anchor(_) | PlacementTarget::Point(_)
        ) {
            rule.side = self.side;
            rule.adjustments.remove(if self.side.axis() == 0 {
                PlacementAdjustments::FLIP_X
            } else {
                PlacementAdjustments::FLIP_Y
            });
            let [x, y] = self.anchor_point;
            let anchor = if matches!(self.target, PlacementTarget::Point(_)) {
                Rect::new(x, y, 0.0, 0.0)
            } else {
                self.bounds
            };
            return compute_placement(anchor, size, viewport, rule).0;
        }
        let [x, y] = self.anchor_point;
        let top = if matches!(self.target, PlacementTarget::ViewportCenter) {
            y - size[1] * 0.5
        } else {
            y
        };
        let view = rule.inner_view(viewport);
        let [left, top] = [x - size[0] * 0.5, top];
        Rect::new(
            left.clamp(view[0][0], view[0][0] + (view[0][1] - size[0]).max(0.0)),
            top.clamp(view[1][0], view[1][0] + (view[1][1] - size[1]).max(0.0)),
            size[0],
            size[1],
        )
    }
}
