//! Parent-relative layout geometry and its forward surface projection.

use fret_render::{Affine2d, ClipBox, ClipContour, Homography2d, PixelSnap, Rect};
use slotmap::SparseSecondaryMap;

use crate::{
    DirtyFlags, NodeId, UiTree,
    tree::{DenseColumn, release_column, update_sparse},
    value::update,
};

pub(crate) type Matrix4 = [[f32; 4]; 4];

pub(crate) fn multiply_matrices(left: Matrix4, right: Matrix4) -> Matrix4 {
    right.map(|[x, y, z, w]| {
        std::array::from_fn(|row| {
            left[0][row] * x + left[1][row] * y + left[2][row] * z + left[3][row] * w
        })
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum TransformSpace {
    Affine(Affine2d),
    Projective(Matrix4),
}

impl TransformSpace {
    pub(crate) const IDENTITY: Self = Self::Affine(Affine2d::IDENTITY);

    pub(crate) fn compose(self, rhs: Self) -> Self {
        match (self, rhs) {
            (Self::Affine(left), Self::Affine(right)) => Self::Affine(left.compose(right)),
            _ => Self::Projective(multiply_matrices(self.matrix(), rhs.matrix())),
        }
    }

    pub(crate) fn matrix(self) -> Matrix4 {
        match self {
            Self::Affine(affine) => affine.matrix(),
            Self::Projective(matrix) => matrix,
        }
    }

    pub(crate) fn affine(self) -> Option<Affine2d> {
        match self {
            Self::Affine(value) => Some(value),
            Self::Projective(_) => None,
        }
    }

    pub(crate) fn snap_affine(self) -> Option<Affine2d> {
        match self {
            Self::Affine(affine) => Some(affine),
            Self::Projective([x, y, _, offset])
                if x[3] == 0.0 && y[3] == 0.0 && offset[3] == 1.0 =>
            {
                Some(Affine2d::from_cols(
                    [x[0], x[1]],
                    [y[0], y[1]],
                    [offset[0], offset[1]],
                ))
            }
            Self::Projective(_) => None,
        }
    }

    pub(crate) fn homography(self) -> Homography2d {
        match self {
            Self::Affine(affine) => Homography2d::from_affine(affine),
            Self::Projective(matrix) => Homography2d::from_mat4_z0(matrix),
        }
    }

    pub(crate) fn bounds(self, bounds: Rect) -> Option<Rect> {
        match self {
            Self::Affine(affine) => Some(affine.bounds(bounds)),
            Self::Projective(_) => self.homography().bounds(bounds),
        }
    }

    pub(crate) fn point(self, point: [f32; 2]) -> Option<[f32; 2]> {
        match self {
            Self::Affine(affine) => Some(affine.point(point)),
            Self::Projective(_) => self.homography().point(point),
        }
    }

    pub(crate) fn unproject(self, point: [f32; 2]) -> Option<[f32; 2]> {
        match self {
            Self::Affine(affine) => Some(affine.inverse(1e-6)?.point(point)),
            Self::Projective(_) => self.homography().unproject(point),
        }
    }

    pub(crate) fn contour_bounds(self, contour: ClipContour<'_>) -> Option<Rect> {
        if contour.is_empty() {
            return None;
        }
        match self {
            Self::Affine(affine) => Some(contour.coarse_bounds(affine)),
            Self::Projective(_) if contour.axes == [true; 2] => self.bounds(contour.bounds),
            Self::Projective(_) => Some(ClipContour::UNBOUNDED),
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct SpatialCache {
    bounds: DenseColumn<Rect>,
    transformed: SparseSecondaryMap<NodeId, TransformSpace>,
    paint_transforms: SparseSecondaryMap<NodeId, Affine2d>,
    dirty_transforms: bool,
}

impl SpatialCache {
    pub(crate) fn insert(&mut self, id: NodeId) {
        self.bounds.insert(id, Rect::default());
    }

    pub(crate) fn remove(&mut self, id: NodeId) {
        self.transformed.remove(id);
        self.paint_transforms.remove(id);
    }

    pub(crate) fn write(&mut self, id: NodeId, local: Rect) -> bool {
        update(&mut self.bounds[id], local)
    }

    pub(crate) fn release_heap_columns(
        self,
        record: &mut dyn FnMut(&'static str, &mut dyn FnMut()),
    ) {
        release_column(record, "spatial.bounds", self.bounds);
        release_column(record, "spatial.transformed", self.transformed);
        release_column(record, "spatial.paint_transforms", self.paint_transforms);
    }
}

impl UiTree {
    /// Overrides a decorative node's paint in border-box coordinates. Hit testing,
    /// semantics, and layout continue to use the geometry without this transform.
    pub fn set_paint_transform(&mut self, id: NodeId, transform: Option<Affine2d>) {
        if self.kind(id).is_some()
            && update_sparse(
                &mut self.spatial.paint_transforms,
                id,
                transform.filter(|&t| t != Affine2d::IDENTITY),
            )
        {
            self.mark_dirty(id, DirtyFlags::PAINT);
        }
    }

    pub(crate) fn has_paint_transforms(&self) -> bool {
        !self.spatial.paint_transforms.is_empty()
    }

    pub(crate) fn paint_space_for_bounds(
        &self,
        id: NodeId,
        bounds: Rect,
    ) -> Option<TransformSpace> {
        let geometry = self.space_for_bounds(id, bounds);
        let Some(&transform) = self.spatial.paint_transforms.get(id) else {
            return geometry;
        };
        let origin = [bounds.x, bounds.y];
        let paint = TransformSpace::Affine(
            Affine2d::translation(origin)
                .compose(transform)
                .compose(Affine2d::translation(origin.map(|px| -px))),
        );
        Some(geometry.map_or(paint, |geometry| paint.compose(geometry)))
    }

    /// The border box projected with the paint-only effects of this node and its ancestors.
    pub fn paint_bounds(&self, id: NodeId) -> Option<Rect> {
        let bounds = self.local_bounds(id)?;
        self.world_space_with(id, |id, parent| {
            self.parent_space_with(id, parent, Self::paint_space_for_bounds)
        })?
        .bounds(Rect::new(0.0, 0.0, bounds.width, bounds.height))
    }

    /// The untransformed border box relative to its Taffy parent.
    pub fn local_bounds(&self, id: NodeId) -> Option<Rect> {
        self.links.contains_key(id).then(|| self.spatial.bounds[id])
    }

    /// The untransformed border box in surface layout coordinates.
    pub fn bounds(&self, id: NodeId) -> Option<Rect> {
        if let Some(bounds) = self.exit_snapshot_bounds(id) {
            return Some(bounds);
        }
        let local = self.local_bounds(id)?;
        let mut parent = self.layout.parent(id);
        let mut sum = [0.0_f64; 2];
        while let Some(id) = parent {
            if let Some(bounds) = self.exit_snapshot_bounds(id) {
                sum[0] += f64::from(bounds.x);
                sum[1] += f64::from(bounds.y);
                break;
            }
            let rect = self.spatial.bounds[id];
            sum[0] += f64::from(rect.x);
            sum[1] += f64::from(rect.y);
            parent = self.layout.parent(id);
        }
        let origin = sum.map(|origin| origin as f32);
        Some(local.translated(origin))
    }

    pub(crate) fn relative_bounds(&self, id: NodeId, bounds: Rect) -> Rect {
        let parent = self
            .layout
            .parent(id)
            .and_then(|parent| self.bounds(parent));
        parent.map_or(bounds, |parent| bounds.translated([-parent.x, -parent.y]))
    }

    pub(crate) fn write_local_bounds(&mut self, id: NodeId, local: Rect) -> bool {
        let Some(old) = self.local_bounds(id) else {
            return false;
        };
        if !self.spatial.write(id, local) {
            return false;
        }
        self.layout_transition_changed(id, old, local);
        if (old.width, old.height) == (local.width, local.height) {
            self.mark_semantic_geometry(id);
        } else {
            self.mark_semantics(id);
        }
        true
    }

    /// Maps a node to its projected parent's coordinates before scroll when the mapping is affine.
    /// Use `None` as the parent for a surface root or a detached overlay.
    pub fn parent_affine(&self, id: NodeId, parent: Option<NodeId>) -> Option<Affine2d> {
        self.parent_space(id, parent)?.affine()
    }

    /// Projects a node's plane into the parent's coordinates before scroll.
    pub fn parent_homography(&self, id: NodeId, parent: Option<NodeId>) -> Option<Homography2d> {
        Some(self.parent_space(id, parent)?.homography())
    }

    pub(crate) fn parent_space(
        &self,
        id: NodeId,
        parent: Option<NodeId>,
    ) -> Option<TransformSpace> {
        self.parent_space_with(id, parent, Self::space_for_bounds)
    }

    fn parent_space_with(
        &self,
        id: NodeId,
        parent: Option<NodeId>,
        effect: impl FnOnce(&Self, NodeId, Rect) -> Option<TransformSpace>,
    ) -> Option<TransformSpace> {
        let local = self.local_bounds(id)?;
        let position = if parent == self.layout.parent(id) {
            local
        } else {
            let bounds = self.bounds(id)?;
            parent
                .and_then(|parent| self.bounds(parent))
                .map_or(bounds, |parent| bounds.translated([-parent.x, -parent.y]))
        };
        let origin = [position.x, position.y];
        let local = Rect::new(0.0, 0.0, local.width, local.height);
        Some(
            TransformSpace::Affine(Affine2d::translation(origin))
                .compose(effect(self, id, local).unwrap_or(TransformSpace::IDENTITY)),
        )
    }

    pub(crate) fn child_space(&self, id: NodeId, world: TransformSpace) -> TransformSpace {
        let scroll = self.visual_scroll_offset(id);
        if scroll == [0.0; 2] {
            world
        } else {
            world.compose(TransformSpace::Affine(Affine2d::translation(
                scroll.map(|px| -px),
            )))
        }
    }

    /// Projects a node's child coordinates to the surface, including visual scroll overshoot.
    pub fn child_homography(&self, id: NodeId) -> Option<Homography2d> {
        Some(self.child_space(id, self.world_space(id)?).homography())
    }

    /// Projects node-local points to the surface when all inherited transforms are affine.
    /// Use [`Self::world_homography`] when the tree uses depth or perspective.
    pub fn world_affine(&self, id: NodeId) -> Option<Affine2d> {
        self.world_space(id)?.affine()
    }

    /// Projects the node-local Z=0 plane to the surface, including inherited scroll and transforms.
    pub fn world_homography(&self, id: NodeId) -> Option<Homography2d> {
        Some(self.world_space(id)?.homography())
    }

    /// Physical pixels per local unit on the node's snapped axes, including portal host scaling.
    /// `scale` is the density of the presenting surface before local transforms.
    pub fn presentation_pixel_density(&self, id: NodeId, scale: f32) -> Option<[f32; 2]> {
        PixelSnap::new(scale, self.world_space(id)?.snap_affine()?).map(PixelSnap::density)
    }

    pub(crate) fn world_space(&self, id: NodeId) -> Option<TransformSpace> {
        if !self.spatial.dirty_transforms
            && let Some(&cached) = self.spatial.transformed.get(id)
        {
            return Some(cached);
        }
        self.compute_world_space(id)
    }

    fn compute_world_space(&self, id: NodeId) -> Option<TransformSpace> {
        let mut world = TransformSpace::IDENTITY;
        let mut node = id;
        let mut remaining = self.len();
        loop {
            remaining = remaining.checked_sub(1)?;
            let parent = self.route_parent(node);
            world = self.parent_space(node, parent)?.compose(world);
            if let Some(parent) = parent {
                world = self
                    .child_space(parent, TransformSpace::IDENTITY)
                    .compose(world);
                node = parent;
            } else if let Some(panel) = self.portal_parent(node) {
                node = panel;
            } else {
                return Some(world);
            }
        }
    }

    pub(crate) fn world_space_with(
        &self,
        id: NodeId,
        to_parent: impl Fn(NodeId, Option<NodeId>) -> Option<TransformSpace>,
    ) -> Option<TransformSpace> {
        let mut world = TransformSpace::IDENTITY;
        let mut node = id;
        // Prepend edges while walking up. A portal root joins its panel's border space,
        // while a routed child joins the parent's scrolled content space.
        let mut remaining = self.len();
        loop {
            remaining = remaining.checked_sub(1)?;
            let parent = self.route_parent(node);
            world = to_parent(node, parent)?.compose(world);
            if let Some(parent) = parent {
                world = self
                    .child_space(parent, TransformSpace::IDENTITY)
                    .compose(world);
                node = parent;
            } else if let Some(panel) = self.portal_parent(node) {
                // Only the first routed branch uses the caller's geometry (for example FLIP preview).
                return Some(self.world_space(panel)?.compose(world));
            } else {
                return Some(world);
            }
        }
    }

    pub(crate) fn invalidate_affines(&mut self) {
        self.spatial.dirty_transforms = !self.transforms.is_empty();
    }

    pub(crate) fn refresh_affines(&mut self) {
        if !self.spatial.dirty_transforms {
            return;
        }
        for id in self.transforms.keys() {
            if let Some(world) = self.compute_world_space(id) {
                self.spatial.transformed.insert(id, world);
            }
        }
        self.spatial.dirty_transforms = false;
        self.track_observation(|stats| stats.affine_refreshes += 1);
    }

    pub(crate) fn clear_affine(&mut self, id: NodeId) {
        self.spatial.transformed.remove(id);
    }

    pub(crate) fn space_for_bounds(&self, id: NodeId, bounds: Rect) -> Option<TransformSpace> {
        self.space_with_layer_projection(id, bounds, self.layer_projections.get(id))
    }

    pub(crate) fn space_with_layer_projection(
        &self,
        id: NodeId,
        bounds: Rect,
        projection: Option<&crate::tree::LayerProjection>,
    ) -> Option<TransformSpace> {
        let sticky = self.sticky_offset(id);
        let offset = projection.map_or([0.0; 2], |projection| projection.offset);
        let offset = [offset[0] + sticky[0], offset[1] + sticky[1]];
        let placement =
            (offset != [0.0; 2]).then(|| TransformSpace::Affine(Affine2d::translation(offset)));
        let flip = self.motion.flips.projection(id, bounds);
        let displayed = flip.map_or(bounds, |(rect, _)| rect);
        let local = self
            .presentation_transform(id, projection)
            .map(|transform| {
                if transform.is_affine() {
                    TransformSpace::Affine(transform.affine(displayed))
                } else {
                    TransformSpace::Projective(transform.matrix4(displayed))
                }
            });
        let local = flip.map_or(local, |(_, resize)| {
            let resize = TransformSpace::Affine(resize);
            Some(local.map_or(resize, |local| local.compose(resize)))
        });
        match (placement, local) {
            (Some(placement), Some(local)) => Some(placement.compose(local)),
            (placement, local) => placement.or(local),
        }
    }

    /// The node's local visual effect in draw space, when present and affine.
    pub fn local_affine(&self, id: NodeId) -> Option<Affine2d> {
        self.space_for_bounds(id, self.bounds(id)?)?.affine()
    }

    pub(crate) fn node_to_surface(&self, id: NodeId) -> Option<TransformSpace> {
        let bounds = self.bounds(id)?;
        Some(
            self.world_space(id)?
                .compose(TransformSpace::Affine(Affine2d::translation([
                    -bounds.x, -bounds.y,
                ]))),
        )
    }

    /// Converts a surface point to the coordinate space returned by [`Self::bounds`].
    pub fn layout_point(&self, id: NodeId, point: [f32; 2]) -> Option<[f32; 2]> {
        self.node_to_surface(id)?.unproject(point)
    }

    /// The projected border box in surface coordinates, clipped to the camera's front half-space.
    pub fn visual_bounds(&self, id: NodeId) -> Option<Rect> {
        let bounds = self.local_bounds(id)?;
        self.world_space(id)?
            .bounds(Rect::new(0.0, 0.0, bounds.width, bounds.height))
    }

    /// Projects a node-local rectangle into surface coordinates, clipped to the camera's front half-space.
    pub fn visual_rect(&self, id: NodeId, local: Rect) -> Option<Rect> {
        self.world_space(id)?.bounds(local)
    }

    pub(crate) fn child_clip_shape(&self, id: NodeId, bounds: Rect) -> Option<ClipBox> {
        let axes = self.styles.clip_axes(id);
        (axes != [false; 2]).then(|| self.padding_clip(id, bounds, axes))
    }

    pub(crate) fn padding_clip(&self, id: NodeId, bounds: Rect, axes: [bool; 2]) -> ClipBox {
        let gutter = self.scrollbar_insets(id);
        let direction = self.layout.direction(id);
        let mut border = self.styles.painted_border(id, direction);
        for (border, gutter) in
            border
                .0
                .iter_mut()
                .zip([gutter.left, gutter.right, gutter.top, gutter.bottom])
        {
            *border += gutter;
        }
        ClipBox::padding_box(
            bounds,
            self.styles.resolved_corners(id, direction),
            border,
            axes,
        )
    }

    pub(crate) fn space_snap(&self, id: NodeId, world: TransformSpace) -> Option<PixelSnap> {
        self.clip_snap(id, world.snap_affine()?)
    }

    pub(crate) fn clip_snap(&self, id: NodeId, world: Affine2d) -> Option<PixelSnap> {
        let (scale, origin) = self.screen_snap(id)?;
        let world = if origin == [0.0; 2] {
            world
        } else {
            Affine2d::translation(origin.map(|pixel| pixel / scale)).compose(world)
        };
        PixelSnap::new(scale, world)
    }

    pub(crate) fn clip_in_surface(&self, id: NodeId) -> Option<Rect> {
        self.clip_in_surface_except(id, |_| false)
    }

    pub(crate) fn clip_in_surface_except(
        &self,
        id: NodeId,
        except: impl Fn(NodeId) -> bool,
    ) -> Option<Rect> {
        self.clip_surface_rect(id, ClipContour::UNBOUNDED, except, |_, _| true)
    }

    fn clip_surface_rect(
        &self,
        id: NodeId,
        mut clip: Rect,
        except: impl Fn(NodeId) -> bool,
        mut intersects: impl FnMut(ClipContour<'_>, TransformSpace) -> bool,
    ) -> Option<Rect> {
        let root = self.routed_root(id);
        if let Some(map) = self.surface_mapping(id).filter(|map| map.has_letterbox()) {
            let [width, height] = map.logical_size();
            clip = clip.intersection(Rect::new(0.0, 0.0, width, height))?;
        }
        if let Some((space, panel)) = self.portal_space(root) {
            let surface = self.layer_surface(root)?;
            clip = clip.intersection(self.placement_viewport(surface)?)?;
            if let Some(panel) = panel {
                let contour = panel.resolve(self.space_snap(root, space));
                clip = clip.intersection(space.contour_bounds(contour)?)?;
                if !intersects(contour, space) {
                    return None;
                }
            }
        }
        for node in self.ancestors(id) {
            if except(node) {
                continue;
            }
            let local = self.local_bounds(node)?;
            let bounds = Rect::new(0.0, 0.0, local.width, local.height);
            let authored = self.styles.box_clip_path(node);
            let shape = (node != id)
                .then(|| self.child_clip_shape(node, bounds))
                .flatten();
            if authored.is_none() && shape.is_none() {
                continue;
            }
            let world = self.world_space(node)?;
            if let Some(authored) = authored {
                let polygon = authored.resolve(bounds)?;
                let contour = polygon.contour();
                clip = clip.intersection(world.contour_bounds(contour)?)?;
                if !intersects(contour, world) {
                    return None;
                }
            }
            if let Some(shape) = shape {
                let contour = shape.resolve(self.space_snap(id, world));
                clip = clip.intersection(world.contour_bounds(contour)?)?;
                if !intersects(contour, world) {
                    return None;
                }
            }
        }
        Some(clip)
    }

    pub(crate) fn visible_anchor_rect(
        &self,
        id: NodeId,
        bounds: Rect,
        viewport: Rect,
    ) -> Option<Rect> {
        let transform = self.node_to_surface(id)?;
        let bounds_in_view = transform.bounds(bounds)?.intersection(viewport)?;
        let shaped = |contour: ClipContour<'_>, world| {
            world != TransformSpace::IDENTITY
                || contour.radii != [0.0; 4]
                || contour.polygon().is_some()
        };
        let mut needs_precision = false;
        let clipped = self.clip_surface_rect(
            id,
            bounds_in_view,
            |_| false,
            |contour, world| {
                needs_precision |= shaped(contour, world);
                true
            },
        )?;
        if !needs_precision {
            return Some(clipped);
        }
        self.clip_surface_rect(
            id,
            clipped,
            |_| false,
            |contour, world| {
                if !shaped(contour, world) {
                    return true;
                }
                let part = match (world.affine(), transform.affine()) {
                    (Some(world), Some(transform)) => world.inverse(1e-6).and_then(|inverse| {
                        inverse
                            .bounds(clipped)
                            .intersection(inverse.compose(transform).bounds(bounds))
                    }),
                    _ => world.homography().inverse().and_then(|inverse| {
                        inverse
                            .bounds(clipped)?
                            .intersection(inverse.compose(transform.homography()).bounds(bounds)?)
                    }),
                };
                part.is_some_and(|part| contour.intersects_rect(part))
            },
        )
    }

    pub(crate) fn visible_rect(&self, id: NodeId, bounds: Rect) -> Option<Rect> {
        self.node_to_surface(id)?
            .bounds(bounds)?
            .intersection(self.clip_in_surface(id)?)
    }
}
