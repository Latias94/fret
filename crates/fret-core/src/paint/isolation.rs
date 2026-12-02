//! Conservative surface-space footprints for automatic group opacity.

use std::{collections::BTreeSet, ops::Range};

use fret_render::Rect;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::{
    PaintNode, PaintOverlay, icon_paint_bounds, overlay_bounds, paint_opacity, paints_backdrop,
    paints_quad, quad_outset,
};
use crate::{NodeId, NodeKind, UiTree, spatial::TransformSpace};

const INLINE_SIBLINGS: usize = 8;
type ClipSpace = (Option<Rect>, TransformSpace);
type SpatialPaint<'a> = (bool, Option<&'a dyn PaintOverlay>);

#[derive(Debug)]
struct PendingFootprint {
    index: usize,
    bounds: Rect,
    world: TransformSpace,
    child_world: TransformSpace,
    children: Option<Rect>,
}

#[derive(Debug, Default)]
pub(super) struct Footprints {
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
        [(clip, world), (child_clip, child_world)]: [ClipSpace; 2],
    ) -> bool {
        self.siblings.clear();
        // Self-paint precedes the child clip and scroll. Each command participates separately.
        for rect in self_paint(tree, node, bounds, world)
            .into_iter()
            .filter_map(|rect| visible_in(rect, clip))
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
            let footprint = self.subtree(tree, order, index, (bounds, child_world), spatial);
            index = order[index].end;
            if let Some(rect) = visible_in(footprint, child_clip)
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
        parent: (Rect, TransformSpace),
        spatial: SpatialPaint<'_>,
    ) -> Option<Rect> {
        loop {
            let node = order[index];
            let (parent_bounds, parent_world) = self
                .pending
                .last()
                .map_or(parent, |parent| (parent.bounds, parent.child_world));
            let mut footprint = if let Some(&cached) = self.subtrees.get(&index) {
                cached
            } else if paint_opacity(tree.styles.flags[node.id].opacity) > 0.0
                && let Some(bounds) = node.rect(tree, Some([parent_bounds.x, parent_bounds.y]))
            {
                let world = if spatial.0 {
                    tree.space_for_bounds(node.id, bounds)
                        .map_or(parent_world, |local| parent_world.compose(local))
                } else {
                    parent_world
                };
                if index + 1 == node.end {
                    node_footprint(tree, node.id, (bounds, world), None, spatial)
                } else {
                    self.pending.push(PendingFootprint {
                        index,
                        bounds,
                        world,
                        child_world: if spatial.0 {
                            tree.child_space(node.id, world)
                        } else {
                            world
                        },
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
                footprint = node_footprint(
                    tree,
                    node.id,
                    (parent.bounds, parent.world),
                    parent.children,
                    spatial,
                );
                self.subtrees.insert(parent.index, footprint);
                self.pending.pop();
            }
        }
    }
}

fn node_footprint(
    tree: &UiTree,
    id: NodeId,
    (bounds, world): (Rect, TransformSpace),
    mut children: Option<Rect>,
    (has_transforms, overlay): SpatialPaint<'_>,
) -> Option<Rect> {
    if let Some(rect) = children
        && let Some(shape) = tree.child_clip_shape(id, bounds)
        && (!has_transforms || tree.screen_snap(id).is_none())
    {
        let contour = shape.resolve(tree.space_snap(id, world));
        children = world
            .contour_bounds(contour)
            .and_then(|clip| rect.intersection(clip));
    }
    let footprint = self_paint(tree, id, bounds, world)
        .into_iter()
        .chain([overlay_bounds(overlay, id, bounds).and_then(|rect| world.bounds(rect))])
        .fold(children, union)?;
    let footprint = if let Some(path) = tree.styles.clip_paths.get(id) {
        let polygon = path.resolve(bounds)?;
        footprint.intersection(world.contour_bounds(polygon.contour())?)?
    } else {
        footprint
    };
    has_area(footprint).then_some(footprint)
}

fn self_paint(tree: &UiTree, id: NodeId, bounds: Rect, world: TransformSpace) -> [Option<Rect>; 3] {
    if !has_area(bounds) {
        return [None; 3];
    }
    let style = super::PaintStyle::new(tree, id);
    let pixel_snap = tree.space_snap(id, world);
    let snap = |rect: Rect| pixel_snap.map_or(rect, |snap| snap.rect(rect));
    let project = |rect| world.bounds(rect);
    let quad = if paints_quad(&style) {
        project(snap(bounds).outset(Default::default(), quad_outset(&style)))
    } else {
        None
    };
    // Text uses its layout box. The renderer accounts for rasterized glyph extents.
    let texture = |direct, rect| {
        if tree.texture_for_paint(id, direct).is_some() {
            (style.visual.tint.a > 0.0).then_some(rect).flatten()
        } else {
            tree.texture_resource(id)
                .and_then(|resource| resource.fallback_color)
                .filter(|color| color.a > 0.0)
                .map(|_| bounds)
        }
        .and_then(|rect| project(snap(rect)))
    };
    let content = match &tree.kinds[id] {
        NodeKind::Text(text)
            if style.visual.text_color.a > 0.0
                && (!text.is_empty() || tree.text_edit(id).is_some()) =>
        {
            project(bounds)
        }
        NodeKind::RichText(text) if !text.text.is_empty() => project(bounds),
        NodeKind::Icon(icon) if !icon.paths().is_empty() && style.visual.text_color.a > 0.0 => {
            icon_paint_bounds(tree, id, icon, world)
        }
        NodeKind::Sprite { texture: id, .. } => texture(Some(*id), Some(bounds)),
        NodeKind::Viewport {
            texture: direct, ..
        } => texture(*direct, tree.viewport_paint_rect(id, bounds)),
        NodeKind::RenderSlot { .. } => project(bounds),
        NodeKind::Custom { vertex_count, .. } if *vertex_count > 0 => project(bounds),
        _ => None,
    };
    let backdrop = if paints_backdrop(tree, id, style.backdrop_blur) {
        project(snap(bounds))
    } else {
        None
    };
    [quad, content, backdrop].map(|rect| rect.filter(|&rect| has_area(rect)))
}

fn visible_in(rect: Option<Rect>, clip: Option<Rect>) -> Option<Rect> {
    let rect = rect?;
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
