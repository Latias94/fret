//! Conservative layout-space footprints for automatic group opacity.

use std::{collections::BTreeSet, ops::Range};

use fret_render::{Affine2d, Rect};
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::{
    PaintBounds, PaintNode, PaintOverlay, overlay_bounds, paint_opacity, paints_backdrop,
    paints_quad, quad_outset, quad_shadow,
};
use crate::{NodeId, NodeKind, UiTree};

const INLINE_SIBLINGS: usize = 8;
type ClipSpace = (Option<Rect>, [f32; 2]);
type SpatialPaint<'a> = (bool, Option<&'a dyn PaintOverlay>);

#[derive(Debug)]
struct PendingFootprint {
    index: usize,
    bounds: PaintBounds,
    children: Option<Rect>,
}

#[derive(Debug, Default)]
pub(super) struct Footprints {
    // A subtree's footprint in its parent's unscrolled layout coordinates.
    // Reuse branch results across nested opacity groups within this extraction.
    subtrees: FxHashMap<usize, Option<Rect>>,
    pending: SmallVec<[PendingFootprint; 8]>,
    siblings: SmallVec<[Rect; INLINE_SIBLINGS]>,
    edges: Vec<(f32, bool, usize)>,
}

impl Footprints {
    pub(super) fn clear(&mut self) {
        self.subtrees.clear();
        self.pending.clear();
    }

    pub(super) fn overlap(
        &mut self,
        tree: &UiTree,
        order: &[PaintNode],
        (node, bounds): (NodeId, Rect),
        children: Range<usize>,
        spatial: SpatialPaint<'_>,
        [node_space, child_space]: [ClipSpace; 2],
    ) -> bool {
        self.siblings.clear();
        // Self-paint precedes the child clip and scroll. Each command participates separately.
        for rect in self_paint(tree, node, bounds, spatial.0)
            .into_iter()
            .filter_map(|rect| visible_in(rect, node_space))
        {
            if self.insert(rect) {
                return true;
            }
        }
        if self.siblings.is_empty()
            && children.start < children.end
            && order[children.start].end == children.end
        {
            return false;
        }
        let mut index = children.start;
        while index < children.end {
            let footprint = self.subtree(tree, order, index, [bounds.x, bounds.y], spatial);
            index = order[index].end;
            if let Some(rect) = visible_in(footprint, child_space)
                && self.insert(rect)
            {
                return true;
            }
        }
        self.siblings.len() > INLINE_SIBLINGS && sweep_overlap(&mut self.siblings, &mut self.edges)
    }

    fn insert(&mut self, rect: Rect) -> bool {
        if self.siblings.len() < INLINE_SIBLINGS
            && self
                .siblings
                .iter()
                .any(|other| other.intersection(rect).is_some())
        {
            return true;
        }
        self.siblings.push(rect);
        false
    }

    fn subtree(
        &mut self,
        tree: &UiTree,
        order: &[PaintNode],
        mut index: usize,
        origin: [f32; 2],
        spatial: SpatialPaint<'_>,
    ) -> Option<Rect> {
        loop {
            let node = order[index];
            let parent_origin = self.pending.last().map_or(origin, |parent| {
                [parent.bounds.rect.x, parent.bounds.rect.y]
            });
            let mut footprint = if let Some(&cached) = self.subtrees.get(&index) {
                cached
            } else if paint_opacity(tree.styles.flags[node.id].opacity) > 0.0
                && let Some(rect) = node.rect(tree, Some(parent_origin))
            {
                let child_clip = node
                    .has_children
                    .then(|| tree.child_clip_shape(node.id, rect))
                    .flatten();
                let bounds = PaintBounds { rect, child_clip };
                if index + 1 == node.end {
                    node_footprint(tree, node.id, bounds, None, spatial)
                } else {
                    self.pending.push(PendingFootprint {
                        index,
                        bounds,
                        children: None,
                    });
                    index += 1;
                    continue;
                }
            } else {
                None
            };
            index = node.end;

            loop {
                let Some(parent) = self.pending.last_mut() else {
                    return footprint;
                };
                parent.children = union(parent.children, footprint);
                let node = order[parent.index];
                if node.end != index {
                    break;
                }
                footprint = node_footprint(tree, node.id, parent.bounds, parent.children, spatial);
                self.subtrees.insert(parent.index, footprint);
                self.pending.pop();
            }
        }
    }
}

fn node_footprint(
    tree: &UiTree,
    id: NodeId,
    PaintBounds {
        rect: bounds,
        child_clip,
    }: PaintBounds,
    mut children: Option<Rect>,
    (has_transforms, overlay): SpatialPaint<'_>,
) -> Option<Rect> {
    if has_transforms {
        children = children.map(|rect| rect.translated(tree.visual_scroll_offset(id).map(|v| -v)));
    }
    if let Some(shape) = child_clip
        && (!has_transforms || tree.layout.clip_scale.is_none())
    {
        let contour = shape.resolve(tree.clip_snap(Affine2d::IDENTITY));
        children =
            children.and_then(|rect| rect.intersection(contour.coarse_bounds(Affine2d::IDENTITY)));
    }
    let mut footprint = self_paint(tree, id, bounds, has_transforms)
        .into_iter()
        .chain([overlay_bounds(overlay, id, bounds)])
        .fold(children, union);
    if has_transforms && let Some(local) = tree.affine_for_bounds(id, bounds) {
        footprint = footprint.map(|rect| local.bounds(rect));
    }
    footprint.filter(|&rect| has_area(rect))
}

fn self_paint(tree: &UiTree, id: NodeId, bounds: Rect, has_transforms: bool) -> [Option<Rect>; 3] {
    if !has_area(bounds) {
        return [None; 3];
    }
    let style = super::PaintStyle::new(tree, id);
    let snap = |rect: Rect| {
        if has_transforms {
            rect
        } else {
            tree.clip_snap(Affine2d::IDENTITY)
                .map_or(rect, |snap| snap.rect(rect))
        }
    };
    let quad = paints_quad(&style, quad_shadow(&style))
        .then(|| snap(bounds).outset(Default::default(), quad_outset(&style)));
    // Text uses its layout box. The renderer accounts for rasterized glyph extents.
    let content = match &tree.kinds[id] {
        NodeKind::Text(text)
            if style.visual.text_color.a > 0.0
                && (!text.is_empty() || tree.text_edit(id).is_some()) =>
        {
            Some(bounds)
        }
        NodeKind::RichText(text) if !text.text.is_empty() => Some(bounds),
        NodeKind::Icon(icon) if style.visual.text_color.a > 0.0 => tree
            .content_bounds(id)
            .map(|bounds| icon.paint_bounds(snap(bounds))),
        NodeKind::Sprite { .. } if style.visual.tint.a > 0.0 => Some(snap(bounds)),
        NodeKind::Viewport { .. } if style.visual.tint.a > 0.0 => {
            Some(snap(tree.viewport_content_rect(id).unwrap_or(bounds)))
        }
        NodeKind::Custom { vertex_count, .. } if *vertex_count > 0 => Some(bounds),
        _ => None,
    };
    let backdrop = paints_backdrop(tree, id, style.backdrop_blur);
    [quad, content, backdrop.then(|| snap(bounds))].map(|rect| rect.filter(|&rect| has_area(rect)))
}

fn visible_in(rect: Option<Rect>, (clip, offset): ClipSpace) -> Option<Rect> {
    let rect = rect?.translated(offset);
    clip.map_or(Some(rect), |clip| rect.intersection(clip))
        .filter(|&rect| has_area(rect))
}

pub(super) fn has_area(rect: Rect) -> bool {
    rect.width > 0.0
        && rect.height > 0.0
        && (rect.x + rect.width).is_finite()
        && (rect.y + rect.height).is_finite()
}

fn union(first: Option<Rect>, second: Option<Rect>) -> Option<Rect> {
    let (Some(a), Some(b)) = (first, second) else {
        return first.or(second);
    };
    let left = a.x.min(b.x);
    let top = a.y.min(b.y);
    let width = (a.x - left + a.width).max(b.x - left + b.width);
    let height = (a.y - top + a.height).max(b.y - top + b.height);
    Some(Rect::new(left, top, width, height))
}

fn sweep_overlap(rects: &mut [Rect], edges: &mut Vec<(f32, bool, usize)>) -> bool {
    rects.sort_unstable_by(|a, b| a.x.total_cmp(&b.x));
    edges.clear();
    edges.extend(
        rects.iter().enumerate().flat_map(|(index, rect)| {
            [(rect.y, true, index), (rect.y + rect.height, false, index)]
        }),
    );
    // End edges sort first so touching rectangles do not overlap.
    edges.sort_unstable_by(|a, b| {
        a.0.partial_cmp(&b.0)
            .expect("finite edges")
            .then(a.1.cmp(&b.1))
    });
    let mut active = BTreeSet::new();
    for &(_, starts, index) in edges.iter() {
        if !starts {
            active.remove(&index);
            continue;
        }
        // Active rectangles share a y interval. Until the first overlap, their x intervals
        // are disjoint, so only the two neighbors in x can intersect an entering rectangle.
        let neighbors = active
            .range(..index)
            .next_back()
            .into_iter()
            .chain(active.range(index..).next());
        if neighbors
            .into_iter()
            .any(|&other| rects[index].intersection(rects[other]).is_some())
        {
            return true;
        }
        active.insert(index);
    }
    false
}
