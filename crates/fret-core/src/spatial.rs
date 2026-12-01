//! Parent-relative layout geometry and its forward surface projection.

use fret_render::{Affine2d, ClipContour, ClipShape, PixelSnap, Rect};
use slotmap::{SecondaryMap, SparseSecondaryMap};
use smallvec::SmallVec;

use crate::{NodeId, UiTree, value::update};

#[derive(Debug, Default)]
pub(crate) struct SpatialCache {
    bounds: SecondaryMap<NodeId, Rect>,
    transformed: SparseSecondaryMap<NodeId, Affine2d>,
    dirty_affines: bool,
}

impl SpatialCache {
    pub(crate) fn insert(&mut self, id: NodeId) {
        self.bounds.insert(id, Rect::default());
    }

    pub(crate) fn remove(&mut self, id: NodeId) {
        self.bounds.remove(id);
        self.transformed.remove(id);
    }

    pub(crate) fn write(&mut self, id: NodeId, local: Rect) -> bool {
        self.bounds
            .get_mut(id)
            .is_some_and(|rect| update(rect, local))
    }
}

impl UiTree {
    /// The untransformed border box relative to its Taffy parent.
    pub fn local_bounds(&self, id: NodeId) -> Option<Rect> {
        self.spatial.bounds.get(id).copied()
    }

    /// The untransformed border box in surface layout coordinates.
    pub fn bounds(&self, id: NodeId) -> Option<Rect> {
        let local = self.local_bounds(id)?;
        let mut parents: SmallVec<[NodeId; 16]> = SmallVec::new();
        let mut parent = self.layout.parent(id);
        while let Some(id) = parent {
            parents.push(id);
            parent = self.layout.parent(id);
        }
        let origin = parents.iter().rev().fold([0.0; 2], |[x, y], &id| {
            let rect = self.spatial.bounds[id];
            [x + rect.x, y + rect.y]
        });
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

    /// Maps node-local coordinates to a projected parent's coordinates before parent scroll.
    /// Use `None` for a surface root or a detached overlay.
    pub fn parent_affine(&self, id: NodeId, parent: Option<NodeId>) -> Option<Affine2d> {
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
        let transform = self
            .transform(id)
            .map_or(Affine2d::IDENTITY, |value| value.affine(local));
        let transform = self
            .motion
            .flips
            .affine(id, local)
            .map_or(transform, |flip| flip.compose(transform));
        let offset = self.layer_offsets.get(id).copied().unwrap_or_default();
        let offset = std::array::from_fn(|i| origin[i] + offset[i]);
        Some(Affine2d::translation(offset).compose(transform))
    }

    pub(crate) fn child_space(&self, id: NodeId, world: Affine2d) -> Affine2d {
        let scroll = self.visual_scroll_offset(id);
        if scroll == [0.0; 2] {
            world
        } else {
            world.compose(Affine2d::translation(scroll.map(|px| -px)))
        }
    }

    /// Projects node-local points to the surface, including inherited scroll and transforms.
    /// This mapping remains valid for singular transforms.
    pub fn world_affine(&self, id: NodeId) -> Option<Affine2d> {
        if !self.spatial.dirty_affines
            && let Some(&cached) = self.spatial.transformed.get(id)
        {
            return Some(cached);
        }
        self.compute_world_affine(id)
    }

    fn compute_world_affine(&self, id: NodeId) -> Option<Affine2d> {
        self.local_bounds(id)?;
        let mut path: SmallVec<[NodeId; 16]> = self.ancestors(id).collect();
        let mut parent = None;
        let mut world = Affine2d::IDENTITY;
        while let Some(node) = path.pop() {
            if let Some(parent) = parent {
                world = self.child_space(parent, world);
            }
            world = world.compose(self.parent_affine(node, parent)?);
            parent = Some(node);
        }
        Some(world)
    }

    pub(crate) fn invalidate_affines(&mut self) {
        self.spatial.dirty_affines = !self.transforms.is_empty();
    }

    pub(crate) fn refresh_affines(&mut self) {
        if !self.spatial.dirty_affines {
            return;
        }
        for id in self.transforms.keys() {
            if let Some(affine) = self.compute_world_affine(id) {
                self.spatial.transformed.insert(id, affine);
            }
        }
        self.spatial.dirty_affines = false;
        self.track_observation(|stats| stats.affine_refreshes += 1);
    }

    pub(crate) fn clear_affine(&mut self, id: NodeId) {
        self.spatial.transformed.remove(id);
    }

    pub(crate) fn affine_for_bounds(&self, id: NodeId, bounds: Rect) -> Option<Affine2d> {
        let placement = self
            .layer_offsets
            .get(id)
            .copied()
            .map(Affine2d::translation);
        let local = self.transform(id).map(|transform| transform.affine(bounds));
        let local = self.motion.flips.affine(id, bounds).map_or(local, |flip| {
            Some(local.map_or(flip, |local| flip.compose(local)))
        });
        match (placement, local) {
            (Some(placement), Some(local)) => Some(placement.compose(local)),
            (placement, local) => placement.or(local),
        }
    }

    /// Maps untransformed surface layout coordinates into the parent's scrolled draw space.
    pub fn local_affine(&self, id: NodeId) -> Option<Affine2d> {
        self.affine_for_bounds(id, self.bounds(id)?)
    }

    pub(crate) fn node_to_surface(&self, id: NodeId) -> Option<Affine2d> {
        let bounds = self.bounds(id)?;
        Some(
            self.world_affine(id)?
                .compose(Affine2d::translation([-bounds.x, -bounds.y])),
        )
    }

    pub(crate) fn node_inverse(&self, id: NodeId) -> Option<Affine2d> {
        self.node_to_surface(id)?.inverse(1e-6)
    }

    /// Converts a surface point to the coordinate space returned by [`Self::bounds`].
    pub fn layout_point(&self, id: NodeId, point: [f32; 2]) -> Option<[f32; 2]> {
        Some(self.node_inverse(id)?.point(point))
    }

    pub fn visual_bounds(&self, id: NodeId) -> Option<Rect> {
        let bounds = self.local_bounds(id)?;
        Some(
            self.world_affine(id)?
                .bounds(Rect::new(0.0, 0.0, bounds.width, bounds.height)),
        )
    }

    pub(crate) fn child_clip_shape(&self, id: NodeId, bounds: Rect) -> Option<ClipShape> {
        let axes = self.styles.flags[id].clip_axes();
        (axes != [false; 2]).then(|| self.padding_clip(id, bounds, axes))
    }

    pub(crate) fn padding_clip(&self, id: NodeId, bounds: Rect, axes: [bool; 2]) -> ClipShape {
        ClipShape::padding_box(
            bounds,
            self.styles.visual[id].corners,
            self.styles.painted_border(id, self.layout.direction(id)),
            axes,
        )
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

    fn clip_in_surface_except(&self, id: NodeId, except: impl Fn(NodeId) -> bool) -> Option<Rect> {
        self.clip_surface_rect(id, ClipContour::UNBOUNDED, except, |_, _, _| true)
    }

    fn clip_surface_rect(
        &self,
        id: NodeId,
        mut clip: Rect,
        except: impl Fn(NodeId) -> bool,
        mut intersects: impl FnMut(ClipContour, Affine2d, Rect) -> bool,
    ) -> Option<Rect> {
        let mut path: SmallVec<[NodeId; 16]> = self.ancestors(id).skip(1).collect();
        if let Some(map) = self.surface_mapping(id).filter(|map| map.has_letterbox()) {
            let [width, height] = map.viewport().size;
            clip = clip.intersection(Rect::new(0.0, 0.0, width, height))?;
        }
        let mut origin = None;
        let mut world = Affine2d::IDENTITY;
        while let Some(node) = path.pop() {
            let bounds = match origin {
                Some(origin) => self.local_bounds(node)?.translated(origin),
                None => self.bounds(node)?,
            };
            if let Some(local) = self.affine_for_bounds(node, bounds) {
                world = world.compose(local);
            }
            if !except(node)
                && let Some(shape) = self.child_clip_shape(node, bounds)
            {
                let contour = shape.resolve(self.clip_snap(id, world));
                if contour.is_empty() {
                    return None;
                }
                clip = clip.intersection(contour.coarse_bounds(world))?;
                if !intersects(contour, world, clip) {
                    return None;
                }
            }
            world = self.child_space(node, world);
            origin = Some([bounds.x, bounds.y]);
        }
        Some(clip)
    }

    pub(crate) fn visible_anchor_rect(
        &self,
        id: NodeId,
        bounds: Rect,
        viewport: Rect,
    ) -> Option<Rect> {
        let affine = self.node_to_surface(id)?;
        let bounds_in_view = affine.bounds(bounds).intersection(viewport)?;
        let mut contours = SmallVec::<[_; 4]>::new();
        let clipped = self.clip_surface_rect(
            id,
            bounds_in_view,
            |_| false,
            |contour, world, _| {
                if contour.radii != [0.0; 4] || world != Affine2d::IDENTITY {
                    contours.push((contour, world));
                }
                true
            },
        )?;
        contours
            .into_iter()
            .all(|(contour, world)| {
                world.inverse(1e-6).is_some_and(|inverse| {
                    let anchor = inverse.compose(affine).bounds(bounds);
                    inverse
                        .bounds(clipped)
                        .intersection(anchor)
                        .is_some_and(|part| contour.intersects_rect(part))
                })
            })
            .then_some(clipped)
    }

    pub(crate) fn visible_rect(&self, id: NodeId, bounds: Rect) -> Option<Rect> {
        self.node_to_surface(id)?
            .bounds(bounds)
            .intersection(self.clip_in_surface(id)?)
    }

    pub(crate) fn visible_rect_except(
        &self,
        id: NodeId,
        bounds: Rect,
        except: impl Fn(NodeId) -> bool,
    ) -> Option<Rect> {
        self.node_to_surface(id)?
            .bounds(bounds)
            .intersection(self.clip_in_surface_except(id, except)?)
    }
}
