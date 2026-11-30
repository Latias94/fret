use bitflags::bitflags;
use fret_render::{Affine2d, Rect};

use super::{axis_overflow, finite, rect_axes};
use crate::{NodeId, UiTree};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlacementSide {
    Above,
    #[default]
    Below,
    Left,
    Right,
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

    pub(crate) fn max_size(self, viewport: Rect) -> [Option<f32>; 2] {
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
    pub(crate) fn refresh_layer_placements(&mut self) {
        for index in 0..self.layers.len() {
            let (surface, layer) = self.layers.entry(index);
            let Some((anchor, rule)) = layer.anchor.zip(layer.placement) else {
                continue;
            };
            let (Some(anchor), Some(viewport), Some(bounds)) = (
                self.visual_bounds(anchor),
                self.layout
                    .view()
                    .map(|metrics| Rect::new(0.0, 0.0, metrics.size.0, metrics.size.1))
                    .or_else(|| self.bounds(surface)),
                self.bounds(layer.root),
            ) else {
                continue;
            };
            let measured = self
                .transform(layer.root)
                .map_or(bounds, |transform| transform.affine(bounds).bounds(bounds));
            let (placed, _) =
                compute_placement(anchor, [measured.width, measured.height], viewport, rule);
            self.set_layer_offset(layer.root, [placed.x - measured.x, placed.y - measured.y]);
        }
    }

    pub(crate) fn placement_affine(&self, id: NodeId) -> Option<Affine2d> {
        self.layer_offsets
            .get(id)
            .copied()
            .map(Affine2d::translation)
    }
}
