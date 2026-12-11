//! Conservative surface-space footprints for automatic group opacity.

use std::{collections::BTreeSet, ops::Range};

use fret_render::Rect;
use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::{
    PaintNode, PaintOverlay, icon_paint_bounds, overlay_bounds, paint_opacity, paints_backdrop,
    paints_quad,
};
use crate::{NodeId, NodeKind, UiTree, spatial::TransformSpace};

const INLINE_SIBLINGS: usize = 8;
type ClipSpace = (Option<Rect>, TransformSpace);
type SpatialPaint<'a> = (bool, Option<&'a dyn PaintOverlay>);

#[derive(Debug, Default, Clone, Copy)]
struct Footprint {
    clipped: Option<Rect>,
    escaped_ring: Option<Rect>,
}

impl Footprint {
    fn include(&mut self, other: Self) {
        self.clipped = union(self.clipped, other.clipped);
        self.escaped_ring = union(self.escaped_ring, other.escaped_ring);
    }

    fn visible_in(self, clip: Option<Rect>) -> Option<Rect> {
        union(visible_in(self.clipped, clip), self.escaped_ring)
    }
}

#[derive(Debug)]
struct PendingFootprint {
    index: usize,
    bounds: Rect,
    world: TransformSpace,
    child_world: TransformSpace,
    children: Footprint,
}

#[derive(Debug, Default)]
pub(super) struct Footprints {
    // Reuse branch results across nested opacity groups within this extraction.
    subtrees: FxHashMap<usize, Footprint>,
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
            .filter_map(|paint| paint.visible_in(clip))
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
            if let Some(rect) = footprint.visible_in(child_clip)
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
    ) -> Footprint {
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
                    tree.paint_space_for_bounds(node.id, bounds)
                        .map_or(parent_world, |local| parent_world.compose(local))
                } else {
                    parent_world
                };
                if index + 1 == node.end {
                    node_footprint(
                        tree,
                        node.id,
                        (bounds, world),
                        Footprint::default(),
                        spatial,
                    )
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
                        children: Footprint::default(),
                    });
                    index += 1;
                    continue;
                }
            } else {
                Footprint::default()
            };
            index = node.end;

            loop {
                let Some(parent) = self.pending.last_mut() else {
                    return footprint;
                };
                parent.children.include(footprint);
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
    mut footprint: Footprint,
    (has_transforms, overlay): SpatialPaint<'_>,
) -> Footprint {
    if let Some(rect) = footprint.clipped
        && let Some(shape) = tree.child_clip_shape(id, bounds)
        && (!has_transforms || tree.screen_snap(id).is_none())
    {
        let contour = shape.resolve(tree.space_snap(id, world));
        footprint.clipped = world
            .contour_bounds(contour)
            .and_then(|clip| rect.intersection(clip));
    }
    for paint in self_paint(tree, id, bounds, world) {
        footprint.include(paint);
    }
    footprint.clipped = union(
        footprint.clipped,
        overlay_bounds(overlay, id, bounds).and_then(|rect| world.bounds(rect)),
    );
    if let Some(path) = tree.styles.box_clip_path(id) {
        let Some(polygon) = path.resolve(bounds) else {
            return Footprint::default();
        };
        footprint.clipped = world
            .contour_bounds(polygon.contour())
            .and_then(|clip| visible_in(footprint.clipped, Some(clip)));
    }
    footprint
}

fn self_paint(tree: &UiTree, id: NodeId, bounds: Rect, world: TransformSpace) -> [Footprint; 4] {
    if !has_area(bounds) {
        return [Footprint::default(); 4];
    }
    let style = super::PaintStyle::new(tree, id);
    let pixel_snap = tree.space_snap(id, world);
    let snap = |rect: Rect| pixel_snap.map_or(rect, |snap| snap.rect(rect));
    let project = |rect| world.bounds(rect).filter(|&rect| has_area(rect));
    let themed = tree.themed_background(id);
    let quad = if paints_quad(&style) || themed.gradient.is_some() {
        let (shadow, ring) = style.quad_outsets();
        let bounds = snap(bounds);
        Footprint {
            clipped: project(bounds.outset(Default::default(), shadow)),
            escaped_ring: ring
                .and_then(|outset| project(bounds.outset(Default::default(), outset))),
        }
    } else {
        Footprint::default()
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
        NodeKind::Text(_) | NodeKind::RichText(_) => {
            text_footprint(tree, id, bounds).and_then(project)
        }
        NodeKind::Icon(icon) if !icon.paths().is_empty() && tree.node_foreground(id).a > 0.0 => {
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
    let clipped = |rect: Option<Rect>| Footprint {
        clipped: rect.filter(|&rect| has_area(rect)),
        escaped_ring: None,
    };
    let background_image = themed.image.and_then(|_| project(snap(bounds)));
    [
        quad,
        clipped(content),
        clipped(backdrop),
        clipped(background_image),
    ]
}

fn text_footprint(tree: &UiTree, id: NodeId, bounds: Rect) -> Option<Rect> {
    let text = tree.text_content(id)?;
    if text.as_str().is_empty() && tree.text_edit(id).is_none() {
        return None;
    }
    let authored = tree.text_style(id);
    let effects = tree.text_effects(id);
    let mut footprint = (tree.node_foreground(id).a > 0.0
        || matches!(text, crate::text::TextContent::Rich(_)))
    .then_some(bounds);
    if let Some(stroke) = effects
        .stroke
        .or_else(|| authored.and_then(|style| style.stroke))
        && stroke.color.a > 0.0
        && stroke.width.is_finite()
        && stroke.width > 0.0
    {
        footprint = union(
            footprint,
            Some(bounds.outset(Default::default(), stroke.width * 0.5)),
        );
    }
    if let Some(shadow) = effects
        .shadow
        .or_else(|| authored.and_then(|style| style.shadow))
        && shadow.color.a > 0.0
        && shadow.offset.into_iter().all(f32::is_finite)
    {
        footprint = union(footprint, Some(bounds.translated(shadow.offset)));
    }
    footprint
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
            .unwrap_or_else(|| a.0.total_cmp(&b.0))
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
