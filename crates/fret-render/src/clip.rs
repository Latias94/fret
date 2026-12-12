//! Shared local contours for screen paint, hit testing, and GPU clips.

use std::hash::{Hash, Hasher};

use crate::{Affine2d, BorderWidths, ClipPolygonId, Corners, Rect};

/// Maximum vertex count accepted by [`ClipPolygon::new`].
pub const MAX_CLIP_POLYGON_VERTICES: usize = 8;

/// Snaps local edges in the physical pixels of an axis-aligned surface transform.
#[derive(Debug, Clone, Copy)]
pub struct PixelSnap {
    scale: [f64; 2],
    offset: [f64; 2],
}

impl PixelSnap {
    /// Builds a snap rule for a finite, axis-aligned transform and positive surface scale.
    #[inline]
    pub fn new(scale: f32, transform: Affine2d) -> Option<Self> {
        Self::with_origin(scale, transform, [0.0; 2])
    }

    /// Builds a snap rule whose surface origin is offset in physical pixels.
    pub fn with_origin(scale: f32, transform: Affine2d, origin: [f32; 2]) -> Option<Self> {
        let [a, b, c, d, x, y] = transform.to_cols_array();
        let (axes, offset, origin) = if b == 0.0 && c == 0.0 {
            ([a, d], [x, y], origin)
        } else if a == 0.0 && d == 0.0 {
            ([b, c], [y, x], [origin[1], origin[0]])
        } else {
            return None;
        };
        if !scale.is_finite()
            || scale <= 0.0
            || axes.into_iter().any(|v| v == 0.0 || !v.is_finite())
            || offset.into_iter().chain(origin).any(|v| !v.is_finite())
        {
            return None;
        }
        let scale = f64::from(scale);
        Some(Self {
            scale: axes.map(|v| f64::from(v) * scale),
            offset: std::array::from_fn(|i| f64::from(offset[i]) * scale + f64::from(origin[i])),
        })
    }

    /// Snaps bounds to physical pixel edges and returns them in local coordinates.
    #[must_use]
    #[inline]
    pub fn rect(self, bounds: Rect) -> Rect {
        let axis = |origin: f32, length: f32, axis: usize| {
            let end = origin + length;
            if !origin.is_finite() || !end.is_finite() || length <= 0.0 {
                return (origin, length);
            }
            let scale = self.scale[axis];
            let offset = self.offset[axis];
            // Keep the shared far edge in layout precision before projecting to pixels.
            let [start, length] =
                snapped_span([origin, end].map(|edge| self.project(edge, axis)), scale);
            (((start - offset) / scale) as f32, (length / scale) as f32)
        };
        let (x, width) = axis(bounds.x, bounds.width, 0);
        let (y, height) = axis(bounds.y, bounds.height, 1);
        Rect::new(x, y, width, height)
    }

    /// Projects a moving box with a continuous correction for each physical edge.
    /// The correction interpolates by remaining travel and agrees with [`Self::rect`]
    /// at both endpoints. Past an endpoint, a spring keeps that endpoint's correction.
    #[must_use]
    pub fn glide_rect(self, bounds: Rect, start: (Self, Rect), rest: (Self, Rect)) -> Rect {
        self.glide_rect_from(bounds, start, rest, None)
    }

    /// Projects moving edges, using a previously displayed local box for an interrupted start.
    #[must_use]
    pub fn glide_rect_from(
        self,
        bounds: Rect,
        start: (Self, Rect),
        rest: (Self, Rect),
        displayed_start: Option<Rect>,
    ) -> Rect {
        let axes = |r: Rect| [[r.x, r.x + r.width], [r.y, r.y + r.height]];
        let project = |(snap, rect): (Self, Rect)| {
            std::array::from_fn::<_, 2, _>(|axis| {
                axes(rect)[axis].map(|edge| snap.project(edge, axis))
            })
        };
        let from = project(start);
        let to = project(rest);
        let now = project((self, bounds));
        let progress = |axis: usize, edge: usize| {
            let span = to[axis][edge] - from[axis][edge];
            (span != 0.0).then(|| ((now[axis][edge] - from[axis][edge]) / span).clamp(0.0, 1.0))
        };
        let fallback = (0..2)
            .flat_map(|axis| (0..2).map(move |edge| (axis, edge)))
            .max_by(|&(a, i), &(b, j)| {
                (to[a][i] - from[a][i])
                    .abs()
                    .total_cmp(&(to[b][j] - from[b][j]).abs())
            })
            .and_then(|(axis, edge)| progress(axis, edge))
            .unwrap_or(1.0);
        let displayed = displayed_start.map(|rect| project((start.0, rect)));
        let [[left, right], [top, bottom]] = std::array::from_fn(|axis| {
            let from_snap = displayed.map_or_else(
                || snap_edges(from[axis], start.0.scale[axis]),
                |edges| edges[axis],
            );
            let to_snap = snap_edges(to[axis], rest.0.scale[axis]);
            std::array::from_fn(|edge| {
                let t = progress(axis, edge).unwrap_or(fallback);
                let correction = (to_snap[edge] - to[axis][edge]) * t
                    + (from_snap[edge] - from[axis][edge]) * (1.0 - t);
                (now[axis][edge] + correction - self.offset[axis]) / self.scale[axis]
            })
        });
        if ![left, right, top, bottom].into_iter().all(f64::is_finite) {
            return bounds;
        }
        let (x, width) = if bounds.width > 0.0 {
            (left as f32, (right - left).max(0.0) as f32)
        } else {
            (bounds.x, bounds.width)
        };
        let (y, height) = if bounds.height > 0.0 {
            (top as f32, (bottom - top).max(0.0) as f32)
        } else {
            (bounds.y, bounds.height)
        };
        Rect::new(x, y, width, height)
    }

    fn project(self, edge: f32, axis: usize) -> f64 {
        f64::from(edge) * self.scale[axis] + self.offset[axis]
    }

    /// Snaps painted widths along each axis and returns them in local coordinates.
    #[must_use]
    #[inline]
    pub fn border(self, border: BorderWidths) -> BorderWidths {
        let [x, y] = self.scale;
        let widths = border.0;
        BorderWidths(std::array::from_fn(|i| {
            let scale = if i < 2 { x } else { y }.abs();
            let width = widths[i];
            if width.is_finite() && width > 0.0 {
                snap_stroke(width, scale)
            } else {
                width
            }
        }))
    }

    /// Physical pixels per local unit along each snapped axis.
    pub fn density(self) -> [f32; 2] {
        self.scale.map(|scale| scale.abs() as f32)
    }

    pub(crate) fn hard_inset(self, spread: f32, offset: [f32; 2]) -> ([f32; 2], [f32; 2]) {
        let density = self.scale.map(f64::abs);
        let spread = density.map(|scale| snap_stroke(spread.abs(), scale).copysign(spread));
        let offset = std::array::from_fn(|axis| {
            let scale = density[axis];
            ((f64::from(offset[axis]) * scale).round() / scale) as f32
        });
        (spread, offset)
    }
}

fn snap_edges(edges: [f64; 2], scale: f64) -> [f64; 2] {
    let [start, span] = snapped_span(edges, scale);
    [start, start + span]
}

fn snapped_span(edges: [f64; 2], scale: f64) -> [f64; 2] {
    let [start, end] = edges.map(|edge| (edge + 0.5).floor());
    [start, (end - start).abs().max(1.0).copysign(scale)]
}

#[cfg(test)]
#[test]
fn moving_edges_keep_their_endpoint_grid_and_glide_between_pixels() {
    let bounds = Rect::new(0.0, 2.2, 10.3, 6.6);
    for density in [1.0, 1.25, 2.0] {
        for direction in [1.0, -1.0] {
            let transform = |x| Affine2d::from_cols([direction, 0.0], [0.0, 1.0], [x, 0.0]);
            let snap = |x| PixelSnap::new(density, transform(x)).unwrap();
            let (start, rest) = (snap(0.2), snap(4.55));
            let (from, to) = ((start, bounds), (rest, bounds));
            assert_eq!(start.glide_rect(bounds, from, to), start.rect(bounds));
            assert_eq!(rest.glide_rect(bounds, from, to), rest.rect(bounds));
            let mut previous = None;
            for x in (0..=32).map(|i| 4.35 + i as f32 * 0.00625) {
                let moving = snap(x).glide_rect(bounds, from, to);
                let edge = transform(x).point([moving.x, moving.y])[0];
                if let Some(previous) = previous {
                    assert!(edge > previous && edge - previous < 0.01);
                }
                previous = Some(edge);
            }
            assert!(PixelSnap::new(density, transform(4.55)).is_some());
        }
    }
}

#[cfg(test)]
#[test]
fn glide_interpolates_the_snap_of_a_stationary_thin_edge() {
    let snap = PixelSnap::new(1.0, Affine2d::IDENTITY).unwrap();
    let start = Rect::new(10.25, 0.0, 0.125, 4.0);
    let end = Rect::new(9.25, 0.0, 1.125, 4.0);
    let at = |bounds| snap.glide_rect(bounds, (snap, start), (snap, end));
    assert_eq!(at(start), Rect::new(10.0, 0.0, 1.0, 4.0));
    assert_eq!(
        at(Rect::new(9.75, 0.0, 0.625, 4.0)),
        Rect::new(9.5, 0.0, 1.0, 4.0)
    );
    assert_eq!(at(end), Rect::new(9.0, 0.0, 1.0, 4.0));
}

fn snap_stroke(width: f32, scale: f64) -> f32 {
    let pixels = if width <= 1.0 && scale < f64::from(1.65_f32) {
        1.0
    } else {
        (f64::from(width) * scale).round().max(1.0)
    };
    (pixels / scale) as f32
}

#[cfg(test)]
#[test]
fn hairlines_stay_one_physical_pixel_until_the_blink_threshold() {
    for (scale, hairline, wide) in [
        (1.0, 1, 2),
        (1.25, 1, 3),
        (1.5, 1, 3),
        (1.65, 2, 3),
        (2.0, 2, 4),
    ] {
        let snap = PixelSnap::new(scale, Affine2d::IDENTITY).unwrap();
        let BorderWidths([left, right, top, bottom]) =
            snap.border(BorderWidths([1.0, 0.0, 2.0, 0.99]));
        assert!(
            (left * scale - hairline as f32).abs() < 1e-6,
            "scale {scale}"
        );
        assert!(
            (bottom * scale - hairline as f32).abs() < 1e-6,
            "scale {scale}"
        );
        assert!((top * scale - wide as f32).abs() < 1e-6, "scale {scale}");
        assert_eq!(right, 0.0);
    }
}

/// A clip in the coordinates of the transform active when it is pushed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ClipShape {
    /// A rectangular or rounded clip with optional padding insets.
    Box(ClipBox),
    /// A convex polygon stored in the same draw list.
    Polygon(ClipPolygonId),
}

impl ClipShape {
    /// Creates a clip with the given bounds and corner radii.
    #[must_use]
    pub const fn new(bounds: Rect, corners: Corners) -> Self {
        Self::Box(ClipBox::new(bounds, corners))
    }

    /// Creates a rectangular clip with square corners.
    #[must_use]
    pub const fn rect(bounds: Rect) -> Self {
        Self::Box(ClipBox::rect(bounds))
    }

    /// Inset the snapped outer box by its painted borders. An open axis forms a strip.
    #[must_use]
    pub const fn padding_box(
        bounds: Rect,
        corners: Corners,
        border: BorderWidths,
        axes: [bool; 2],
    ) -> Self {
        Self::Box(ClipBox::padding_box(bounds, corners, border, axes))
    }
}

/// A rectangular or rounded clip with optional padding insets and open axes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClipBox {
    /// Outer box in local logical coordinates, before snapping and insetting.
    pub bounds: Rect,
    /// Corner radii of the outer box in logical pixels.
    pub corners: Corners,
    border: BorderWidths,
    axes: [bool; 2],
}

impl ClipBox {
    /// Creates a clip on both axes with no border insets.
    #[must_use]
    pub const fn new(bounds: Rect, corners: Corners) -> Self {
        Self::padding_box(bounds, corners, BorderWidths::all(0.0), [true; 2])
    }

    /// Creates a rectangular clip on both axes with square corners.
    #[must_use]
    pub const fn rect(bounds: Rect) -> Self {
        Self::new(bounds, Corners::all(0.0))
    }

    /// Inset the snapped outer box by its painted borders. An open axis forms a strip.
    #[must_use]
    #[inline]
    pub const fn padding_box(
        bounds: Rect,
        corners: Corners,
        border: BorderWidths,
        axes: [bool; 2],
    ) -> Self {
        Self {
            bounds,
            corners,
            border,
            axes,
        }
    }

    /// Replaces the outer bounds and resolves the painted border widths at this density.
    #[must_use]
    pub fn with_snapped_bounds(self, bounds: Rect, snap: PixelSnap) -> Self {
        Self {
            bounds,
            border: snap.border(self.border),
            ..self
        }
    }

    /// Resolves the contour after applying optional pixel snapping to the outer box and borders.
    #[must_use]
    #[inline]
    pub fn resolve(self, snap: Option<PixelSnap>) -> ClipContour<'static> {
        let Self {
            mut bounds,
            corners,
            mut border,
            axes,
        } = self;
        if let Some(snap) = snap {
            bounds = snap.rect(bounds);
            border = snap.border(border);
        }
        let [left, right, top, bottom] = border.sanitized().0;
        let cap = (bounds.width.min(bounds.height) * 0.5).max(0.0);
        let mut radii = if axes == [true; 2] {
            bytemuck::cast::<_, [f32; 4]>(corners).map(|r| {
                if (12.0 * r).is_finite() {
                    r.clamp(0.0, cap)
                } else {
                    0.0
                }
            })
        } else {
            [0.0; 4]
        };
        let outer = bounds;
        let bounds = Rect::new(
            bounds.x + left,
            bounds.y + top,
            bounds.width - (left + right),
            bounds.height - (top + bottom),
        );
        let mut insets = [0; 2];
        let mut outer_bounds = None;
        let mut elliptical = false;
        if radii != [0.0; 4] {
            let widths = [left, right, top, bottom];
            if widths == [left; 4] {
                radii = radii.map(|r| (r - left).max(0.0));
            } else if bounds.width > 0.0 && bounds.height > 0.0 {
                let corner_insets = [
                    left.max(top),
                    right.max(top),
                    right.max(bottom),
                    left.max(bottom),
                ];
                if radii
                    .into_iter()
                    .zip(corner_insets)
                    .all(|(radius, inset)| radius <= inset)
                {
                    radii = [0.0; 4];
                } else {
                    // Bounds retain exact widths. Only radius deductions use the packed insets.
                    elliptical = true;
                    let [l, r, t, b] = widths.map(encode_inset);
                    insets = [l | r << 16, t | b << 16];
                    let (rx, ry) = padding_radii(radii, insets);
                    if padding_scale(bounds, rx, ry) < 1.0 {
                        outer_bounds = Some(outer);
                    }
                }
            }
        }
        ClipContour {
            bounds,
            radii,
            insets,
            axes,
            outer_bounds,
            elliptical,
            polygon: None,
        }
    }

    pub(crate) fn fingerprint(self, hash: &mut impl Hasher) {
        hash.write(bytemuck::bytes_of(&self.bounds));
        hash.write(bytemuck::bytes_of(&self.corners));
        hash.write(bytemuck::bytes_of(&self.border));
        self.axes.hash(hash);
    }
}

/// A finite, strictly convex polygon in clip-local coordinates.
#[derive(Debug, Clone, PartialEq)]
pub struct ClipPolygon {
    bounds: Rect,
    vertices: [[f32; 2]; MAX_CLIP_POLYGON_VERTICES],
    planes: [[f32; 3]; MAX_CLIP_POLYGON_VERTICES],
    len: u8,
}

impl ClipPolygon {
    /// Takes 3–8 vertices in boundary order, in either winding, without repeating the first.
    /// Rejects non-finite, crossed, concave, duplicate, and collinear input.
    pub fn new(vertices: &[[f32; 2]]) -> Option<Self> {
        let len = vertices.len();
        if !(3..=MAX_CLIP_POLYGON_VERTICES).contains(&len)
            || !vertices.iter().flatten().all(|coord| coord.is_finite())
        {
            return None;
        }
        let vertices64 = |index: usize| vertices[index].map(f64::from);
        let [first, second, third] = std::array::from_fn(vertices64);
        let edge = |from: [f64; 2], to: [f64; 2]| [to[0] - from[0], to[1] - from[1]];
        let cross = |[ax, ay]: [f64; 2], [bx, by]: [f64; 2]| ax * by - ay * bx;
        let turn = cross(edge(first, second), edge(first, third));
        if turn == 0.0 {
            return None;
        }
        let winding = turn.signum();
        let mut min = first;
        let mut max = first;
        let mut planes = [[0.0; 3]; MAX_CLIP_POLYGON_VERTICES];
        for (index, plane) in planes[..len].iter_mut().enumerate() {
            let next = (index + 1) % len;
            let start = vertices64(index);
            let direction = edge(start, vertices64(next));
            for other in (0..len).filter(|&other| other != index && other != next) {
                if winding * cross(direction, edge(start, vertices64(other))) <= 0.0 {
                    return None;
                }
            }
            let [dx, dy] = direction;
            let length = dx.hypot(dy);
            let nx = (winding * dy / length) as f32;
            let ny = (-winding * dx / length) as f32;
            let offset = -vertices
                .iter()
                .map(|&[x, y]| nx * x + ny * y)
                .fold(f32::NEG_INFINITY, f32::max);
            if !offset.is_finite() {
                return None;
            }
            *plane = [nx, ny, offset];
            for axis in 0..2 {
                min[axis] = min[axis].min(start[axis]);
                max[axis] = max[axis].max(start[axis]);
            }
        }
        let mut polygon = Self {
            bounds: Rect::enclosing(min, max)?,
            vertices: [[0.0; 2]; MAX_CLIP_POLYGON_VERTICES],
            planes,
            len: len as u8,
        };
        polygon.vertices[..len].copy_from_slice(vertices);
        Some(polygon)
    }

    /// Returns the axis-aligned box enclosing all vertices.
    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    /// Returns the vertices in the original boundary order.
    pub fn vertices(&self) -> &[[f32; 2]] {
        &self.vertices[..usize::from(self.len)]
    }

    /// Returns unit-normal planes `[nx, ny, offset]` with `nx*x + ny*y + offset <= 0` inside.
    pub fn planes(&self) -> &[[f32; 3]] {
        &self.planes[..usize::from(self.len)]
    }

    /// Borrows the polygon as a resolved contour in the polygon's coordinate space.
    pub fn contour(&self) -> ClipContour<'_> {
        ClipContour {
            bounds: self.bounds,
            radii: [0.0; 4],
            insets: [0; 2],
            axes: [true; 2],
            outer_bounds: None,
            elliptical: false,
            polygon: Some(self),
        }
    }

    pub(crate) fn fingerprint(&self, hash: &mut impl Hasher) {
        self.len.hash(hash);
        hash.write(bytemuck::cast_slice(self.vertices()));
    }
}

/// A resolved clip in local coordinates, borrowing polygon data when present.
#[derive(Debug, Clone, Copy)]
pub struct ClipContour<'a> {
    /// Local bounds after snapping and insetting.
    pub bounds: Rect,
    /// Corner bases in top-left, top-right, bottom-right, bottom-left order.
    pub radii: [f32; 4],
    /// Two pairs of half-precision deductions, left/right and top/bottom.
    pub insets: [u32; 2],
    /// Whether clipping is enabled along the X and Y axes, respectively.
    pub axes: [bool; 2],
    outer_bounds: Option<Rect>,
    elliptical: bool,
    polygon: Option<&'a ClipPolygon>,
}

impl<'a> ClipContour<'a> {
    /// Coarse bounds for the absence of a clip. Shader clip records always use finite local boxes.
    pub const UNBOUNDED: Rect = Rect::new(-1.0e15, -1.0e15, 2.0e15, 2.0e15);

    /// Returns the polygon if this is a polygonal contour.
    pub fn polygon(self) -> Option<&'a ClipPolygon> {
        self.polygon
    }

    /// Asymmetric insets can leave part of an inner ellipse outside the painted outer corner.
    /// Intersect both boundaries to match the filled portion of the quad.
    pub fn outer_boundary(self) -> Option<Self> {
        Some(Self {
            bounds: self.outer_bounds?,
            outer_bounds: None,
            insets: [0; 2],
            elliptical: false,
            ..self
        })
    }

    /// Uses the inset contour calculation even when all packed deductions rounded to zero.
    pub fn is_elliptical(self) -> bool {
        self.elliptical
    }

    /// Reports whether any clipped axis has zero or negative extent.
    #[inline]
    pub fn is_empty(self) -> bool {
        let [x, y] = self.axes;
        (x && self.bounds.width <= 0.0) || (y && self.bounds.height <= 0.0)
    }

    /// Returns the box between the corner ellipses, inset by a local AA margin.
    #[must_use]
    pub fn safe_inner_rect(self, margin: f32) -> Option<Rect> {
        if self.polygon.is_some() || self.axes != [true; 2] || self.is_empty() {
            return None;
        }
        let inner = |contour: Self| {
            let bounds = contour.bounds;
            let (rx, ry) = if contour.elliptical {
                let (rx, ry) = padding_radii(contour.radii, contour.insets);
                let scale = padding_scale(bounds, rx, ry);
                (rx.map(|r| r * scale), ry.map(|r| r * scale))
            } else {
                (contour.radii, contour.radii)
            };
            let left = bounds.x + rx[0].max(rx[3]) + margin;
            let right = bounds.x + bounds.width - rx[1].max(rx[2]) - margin;
            let top = bounds.y + ry[0].max(ry[1]) + margin;
            let bottom = bounds.y + bounds.height - ry[2].max(ry[3]) - margin;
            (left < right && top < bottom).then(|| Rect::new(left, top, right - left, bottom - top))
        };
        let bounds = inner(self)?;
        if let Some(outer) = self.outer_boundary() {
            bounds.intersection(inner(outer)?)
        } else {
            Some(bounds)
        }
    }

    /// Conservative surface bounds. Re-expand an open local axis before testing each world axis.
    #[must_use]
    #[inline]
    pub fn coarse_bounds(self, transform: Affine2d) -> Rect {
        if self.axes == [true; 2] {
            return transform.bounds(self.bounds);
        }
        let [x, y] = self.axes;
        let [a, b, c, d, _, _] = transform.to_cols_array();
        let local = Rect::new(
            if x { self.bounds.x } else { 0.0 },
            if y { self.bounds.y } else { 0.0 },
            if x { self.bounds.width } else { 0.0 },
            if y { self.bounds.height } else { 0.0 },
        );
        let bounds = transform.bounds(local);
        let clip_x = (x || a == 0.0) && (y || c == 0.0);
        let clip_y = (x || b == 0.0) && (y || d == 0.0);
        Rect::new(
            if clip_x { bounds.x } else { Self::UNBOUNDED.x },
            if clip_y { bounds.y } else { Self::UNBOUNDED.y },
            if clip_x {
                bounds.width
            } else {
                Self::UNBOUNDED.width
            },
            if clip_y {
                bounds.height
            } else {
                Self::UNBOUNDED.height
            },
        )
    }

    /// Tests whether a local point is inside the resolved clip.
    pub fn contains(self, point: [f32; 2]) -> bool {
        if let Some(polygon) = self.polygon() {
            let [x, y] = point;
            return x.is_finite()
                && y.is_finite()
                && polygon
                    .planes()
                    .iter()
                    .all(|&[nx, ny, offset]| nx * x + ny * y + offset <= 0.0);
        }
        self.contains_point(point)
            && self
                .outer_boundary()
                .is_none_or(|outer| outer.contains_point(point))
    }

    /// Tests for an area of overlap with a local rectangle. Edge-only contact does not count.
    pub fn intersects_rect(self, rect: Rect) -> bool {
        self.intersects_local_rect(rect)
            && self
                .outer_boundary()
                .is_none_or(|outer| outer.intersects_local_rect(rect))
    }

    fn intersects_local_rect(self, rect: Rect) -> bool {
        let Some(visible) = self.coarse_bounds(Affine2d::IDENTITY).intersection(rect) else {
            return false;
        };
        if let Some(polygon) = self.polygon() {
            return polygon.planes().iter().all(|&[nx, ny, offset]| {
                let x = if nx >= 0.0 {
                    visible.x
                } else {
                    visible.x + visible.width
                };
                let y = if ny >= 0.0 {
                    visible.y
                } else {
                    visible.y + visible.height
                };
                nx * x + ny * y + offset < 0.0
            });
        }
        if self.radii == [0.0; 4] {
            return true;
        }
        let (rx, ry) = padding_radii(self.radii, self.insets);
        let scale = padding_scale(self.bounds, rx, ry);
        let right = visible.x + visible.width - self.bounds.x;
        let bottom = visible.y + visible.height - self.bounds.y;
        let left = self.bounds.x + self.bounds.width - visible.x;
        let top = self.bounds.y + self.bounds.height - visible.y;
        let dx = [right, left, left, right];
        let dy = [bottom, bottom, top, top];
        (0..4).all(|i| {
            let (x, y) = (rx[i] * scale, ry[i] * scale);
            dx[i] >= x || dy[i] >= y || (1.0 - dx[i] / x).powi(2) + (1.0 - dy[i] / y).powi(2) < 1.0
        })
    }

    fn contains_point(self, [x, y]: [f32; 2]) -> bool {
        let Rect {
            x: left,
            y: top,
            width,
            height,
        } = self.bounds;
        let (x, y) = (x - left, y - top);
        if self.is_empty()
            || self.axes[0] && !(0.0..=width).contains(&x)
            || self.axes[1] && !(0.0..=height).contains(&y)
        {
            return false;
        }
        if self.radii == [0.0; 4] {
            return true;
        }
        let (rx, ry) = padding_radii(self.radii, self.insets);
        let factor = padding_scale(self.bounds, rx, ry);
        let dx = [x, width - x, width - x, x];
        let dy = [y, y, height - y, height - y];
        (0..4).all(|i| {
            let (rx, ry) = (rx[i] * factor, ry[i] * factor);
            if dx[i] >= rx || dy[i] >= ry {
                return true;
            }
            let (x, y) = (1.0 - dx[i] / rx, 1.0 - dy[i] / ry);
            x * x + y * y <= 1.0
        })
    }
}

fn padding_radii(radii: [f32; 4], [lr, tb]: [u32; 2]) -> ([f32; 4], [f32; 4]) {
    let [left, right, top, bottom] = [lr, lr >> 16, tb, tb >> 16].map(decode_inset);
    let horizontal = [left, right, right, left];
    let vertical = [top, top, bottom, bottom];
    (
        std::array::from_fn(|i| (radii[i] - horizontal[i]).max(0.0)),
        std::array::from_fn(|i| (radii[i] - vertical[i]).max(0.0)),
    )
}

fn padding_scale(bounds: Rect, rx: [f32; 4], ry: [f32; 4]) -> f32 {
    (bounds.width / (rx[0] + rx[1]).max(rx[2] + rx[3]).max(1e-20))
        .min(bounds.height / (ry[0] + ry[3]).max(ry[1] + ry[2]).max(1e-20))
        .min(1.0)
}

// Keep these conversions in sync with fret_encode_inset and fret_decode_inset in WGSL.
// Round down so an unscaled inner ellipse stays within the painted outer corner.
fn encode_inset(width: f32) -> u32 {
    let bits = (width.to_bits() & 0x7fff_ffff).min(0x477f_e000);
    let exponent = bits >> 23;
    match exponent {
        0..=102 => 0,
        103..=112 => ((bits & 0x7f_ffff) | 0x80_0000) >> (126 - exponent),
        _ => (bits - (112 << 23)) >> 13,
    }
}

fn decode_inset(bits: u32) -> f32 {
    let bits = bits & 0xffff;
    let value = if bits == 0 {
        0
    } else if bits < 0x0400 {
        let shift = bits.leading_zeros() - 21;
        ((113 - shift) << 23) | (((bits << shift) & 0x03ff) << 13)
    } else {
        (bits << 13) + (112 << 23)
    };
    f32::from_bits(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polygon_planes_include_edges_and_reject_points_just_outside_in_both_windings() {
        let forward = [[0.0, 0.0], [8.0, 0.0], [0.0, 8.0]];
        let reverse = [forward[0], forward[2], forward[1]];
        for vertices in [forward, reverse] {
            let polygon = ClipPolygon::new(&vertices).unwrap();
            assert_eq!(polygon.bounds(), Rect::new(0.0, 0.0, 8.0, 8.0));
            assert_eq!(polygon.vertices(), &vertices);
            assert_eq!(polygon.planes().len(), vertices.len());
            assert!(
                polygon
                    .planes()
                    .iter()
                    .all(|&[nx, ny, _]| { (nx.hypot(ny) - 1.0).abs() < 1e-6 })
            );

            let contour = polygon.contour();
            assert!(std::ptr::eq(contour.polygon().unwrap(), &polygon));
            assert_eq!(contour.axes, [true; 2]);
            assert!(!contour.is_empty());
            assert!(!contour.is_elliptical());
            assert!(contour.outer_boundary().is_none());
            for point in [
                vertices[0],
                vertices[1],
                vertices[2],
                [2.0, 2.0],
                [4.0, 4.0],
            ] {
                assert!(contour.contains(point), "{point:?}");
            }
            for point in [
                [7.0, 7.0],
                [2.0, -f32::EPSILON],
                [4.0, 4.0001],
                [f32::NAN, 0.0],
            ] {
                assert!(!contour.contains(point), "{point:?}");
            }
            assert!(!contour.intersects_rect(Rect::new(5.0, 5.0, 2.0, 2.0)));
            assert!(!contour.intersects_rect(Rect::new(4.0, 4.0, 1.0, 1.0)));
            assert!(contour.intersects_rect(Rect::new(3.99, 4.0, 1.0, 1.0)));
            assert!(contour.intersects_rect(Rect::new(-1.0, -1.0, 10.0, 10.0)));
            assert_eq!(
                contour.coarse_bounds(Affine2d::translation([1.0, -2.0])),
                Rect::new(1.0, -2.0, 8.0, 8.0)
            );
        }
    }

    #[test]
    fn polygon_storage_caps_vertices_and_rejects_non_convex_or_invalid_boundaries() {
        let octagon = [
            [2.0, 0.0],
            [4.0, 0.0],
            [6.0, 2.0],
            [6.0, 4.0],
            [4.0, 6.0],
            [2.0, 6.0],
            [0.0, 4.0],
            [0.0, 2.0],
        ];
        assert_eq!(
            ClipPolygon::new(&octagon).unwrap().planes().len(),
            MAX_CLIP_POLYGON_VERTICES
        );
        assert!(ClipPolygon::new(&octagon[..2]).is_none());
        assert!(ClipPolygon::new(&[[0.0; 2]; MAX_CLIP_POLYGON_VERTICES + 1]).is_none());
        let crossed = [[0.0, 0.0], [4.0, 4.0], [0.0, 4.0], [4.0, 0.0]];
        let star = [
            [0.0, -3.0],
            [2.0, 3.0],
            [-3.0, -1.0],
            [3.0, -1.0],
            [-2.0, 3.0],
        ];
        let concave = [[0.0, 0.0], [4.0, 0.0], [1.0, 1.0], [4.0, 4.0], [0.0, 4.0]];
        let collinear = [[0.0, 0.0], [4.0, 0.0], [4.0, 2.0], [4.0, 4.0], [0.0, 4.0]];
        let repeated = [[0.0, 0.0], [4.0, 0.0], [4.0, 4.0], [0.0, 4.0], [0.0, 0.0]];
        let duplicate = [[0.0, 0.0], [4.0, 0.0], [4.0, 4.0], [4.0, 0.0], [0.0, 4.0]];
        let non_finite = [[0.0, 0.0], [4.0, 0.0], [f32::INFINITY, 4.0]];
        let nan = [[0.0, 0.0], [4.0, 0.0], [0.0, f32::NAN]];
        for invalid in [
            crossed.as_slice(),
            &star,
            &concave,
            &collinear,
            &repeated,
            &duplicate,
            &non_finite,
            &nan,
        ] {
            assert!(ClipPolygon::new(invalid).is_none(), "{invalid:?}");
        }
    }

    #[test]
    fn rectangular_strips_preserve_snapping_and_reexpand_open_transformed_axes() {
        let clip = ClipBox::padding_box(
            Rect::new(1.2, 2.3, 10.4, 11.2),
            Corners::all(7.0),
            BorderWidths([0.0, 0.0, 1.0, 1.0]),
            [false, true],
        );
        let snap = PixelSnap::new(2.0, Affine2d::IDENTITY).unwrap();
        let contour = clip.resolve(Some(snap));
        assert_eq!(contour.bounds, Rect::new(1.0, 3.5, 10.5, 9.0));
        assert_eq!(contour.radii, [0.0; 4]);
        assert!(contour.polygon().is_none());
        assert!(contour.contains([1e5, 3.5]));
        assert!(!contour.contains([1e5, 3.49]));
        assert!(contour.intersects_rect(Rect::new(1e5, 8.0, 1.0, 1.0)));
        let swapped = Affine2d::from_cols([0.0, 1.0], [-1.0, 0.0], [20.0, 30.0]);
        assert_eq!(
            contour.coarse_bounds(swapped),
            Rect::new(
                7.5,
                ClipContour::UNBOUNDED.y,
                9.0,
                ClipContour::UNBOUNDED.height
            )
        );
    }

    #[test]
    fn packed_insets_round_down_and_saturate() {
        assert_eq!(encode_inset(-0.0), 0);
        assert_eq!(encode_inset(f32::MAX), 0x7bff);
        assert_eq!(decode_inset(0x7bff), 65504.0);
        assert_eq!(decode_inset(0x3c00), 1.0);
        assert_eq!(decode_inset(0x0400), 2.0_f32.powi(-14));
        assert_eq!(decode_inset(0x0001), 2.0_f32.powi(-24));
        for bits in 1..=0x7bff {
            let a = decode_inset(bits - 1);
            let b = decode_inset(bits);
            assert!(a < b);
            assert_eq!(encode_inset(b), bits);
            assert_eq!(encode_inset(b.next_down()), bits - 1);
        }
    }

    #[test]
    fn asymmetric_clip_only_retains_the_contours_it_needs() {
        let bounds = Rect::new(0.0, 0.0, 48.0, 40.0);
        let resolve = |widths, radius| {
            ClipBox::padding_box(
                bounds,
                Corners::all(radius),
                BorderWidths(widths),
                [true; 2],
            )
            .resolve(None)
        };
        let sharp = resolve([8.0, 9.0, 0.0, 3.0], 6.0);
        assert_eq!(sharp.radii, [0.0; 4]);
        assert_eq!(sharp.insets, [0; 2]);
        assert!(sharp.outer_boundary().is_none());
        assert!(sharp.contains([8.0, 0.0]));

        let width = 8.0 + 5.0 / 1024.0;
        let sharp_fractional = resolve([width, width, 0.0, 0.0], width);
        assert_eq!(sharp_fractional.radii, [0.0; 4]);
        assert!(sharp_fractional.contains([width, 0.0]));

        let rounded_fractional = resolve([width, 0.0, 0.0, 0.0], 8.0 + 1.0 / 128.0);
        assert!(rounded_fractional.outer_boundary().is_none());
        assert!(!rounded_fractional.contains([width, 0.0]));
        assert!(rounded_fractional.contains([9.0, 0.0]));

        let rounded = resolve([3.0, 2.0, 1.0, 0.0], 8.0);
        assert!(rounded.outer_boundary().is_none());
        assert!(!rounded.contains([3.0, 1.0]));

        let squeezed = resolve([31.0, 0.0, 0.0, 4.0], 20.0);
        assert_eq!(squeezed.outer_boundary().unwrap().bounds, bounds);
    }

    #[test]
    fn safe_inner_rect_uses_the_resolved_elliptical_radii() {
        let contour = ClipBox::padding_box(
            Rect::new(0.0, 0.0, 64.0, 48.0),
            Corners::all(10.0),
            BorderWidths([6.0, 2.0, 4.0, 1.0]),
            [true; 2],
        )
        .resolve(None);
        assert!(contour.is_elliptical());
        assert_eq!(
            contour.safe_inner_rect(1.0),
            Some(Rect::new(11.0, 11.0, 42.0, 26.0))
        );

        let circle = ClipBox::new(Rect::new(0.0, 0.0, 16.0, 16.0), Corners::all(8.0));
        assert_eq!(circle.resolve(None).safe_inner_rect(1.0), None);
    }
}
