//! Parent-relative layout geometry and its forward surface projection.

use fret_render::{Affine2d, ClipBox, ClipContour, Homography2d, PixelSnap, Rect};
use slotmap::SparseSecondaryMap;

use crate::{
    DirtyFlags, FlipMode, NodeId, UiTree,
    tree::{DenseColumn, release_column, update_sparse},
    value::update,
};

pub(crate) type Matrix4 = [[f32; 4]; 4];

const NEAR_W: f64 = 1.0e-4_f32 as f64;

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

#[derive(Debug, Clone, Copy)]
pub(crate) struct FlipProjection {
    pub(crate) bounds: Rect,
    pub(crate) mode: FlipMode,
}

impl FlipProjection {
    fn redraw_bounds(self, layout: Rect) -> Rect {
        if self.mode == FlipMode::Redraw {
            Rect::new(layout.x, layout.y, self.bounds.width, self.bounds.height)
        } else {
            layout
        }
    }

    fn affine(self, layout: Rect, redraw: bool) -> Affine2d {
        let [x, y] = [layout.x, layout.y];
        let [sx, sy] = if redraw && self.mode == FlipMode::Redraw {
            [1.0; 2]
        } else {
            [
                self.bounds.width / layout.width,
                self.bounds.height / layout.height,
            ]
        };
        Affine2d::from_cols(
            [sx, 0.0],
            [0.0, sy],
            [self.bounds.x - x * sx, self.bounds.y - y * sy],
        )
    }
}

pub(crate) type PaintProjection = (Rect, Option<TransformSpace>);

#[derive(Debug, Clone, Copy)]
pub(crate) struct ProjectionSpace {
    pub(crate) world: TransformSpace,
    pub(crate) preserve_pixel_edges: bool,
    endpoints: Option<[TransformSpace; 2]>,
}

impl ProjectionSpace {
    pub(crate) const fn new(world: TransformSpace) -> Self {
        Self {
            world,
            preserve_pixel_edges: false,
            endpoints: None,
        }
    }

    pub(crate) const fn has_endpoints(self) -> bool {
        self.endpoints.is_some()
    }

    pub(crate) fn compose(self, local: TransformSpace) -> Self {
        Self {
            world: self.world.compose(local),
            endpoints: self
                .endpoints
                .map(|worlds| worlds.map(|world| world.compose(local))),
            ..self
        }
    }

    pub(crate) fn translated(self, offset: [f32; 2]) -> Self {
        let shift = TransformSpace::Affine(Affine2d::translation(offset));
        Self {
            world: shift.compose(self.world),
            endpoints: self
                .endpoints
                .map(|worlds| worlds.map(|world| shift.compose(world))),
            ..self
        }
    }
}

pub(crate) type PixelGrid = (f32, [f32; 2]);

#[derive(Debug, Clone, Copy)]
pub(crate) struct GlideStart {
    grid: PixelGrid,
    edges: [f32; 4],
}

impl GlideStart {
    pub(crate) fn bits(self) -> ([u32; 3], [u32; 4]) {
        let (scale, [x, y]) = self.grid;
        (
            [scale, x, y].map(f32::to_bits),
            self.edges.map(f32::to_bits),
        )
    }

    fn apply(self, bounds: Rect) -> Rect {
        let [left, right, top, bottom] = self.edges;
        Rect::new(
            bounds.x + left,
            bounds.y + top,
            bounds.width + right - left,
            bounds.height + bottom - top,
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Glide {
    pub(crate) current: PixelSnap,
    start: (PixelSnap, Rect),
    rest: (PixelSnap, Rect),
    displayed_start: Option<Rect>,
}

impl Glide {
    pub(crate) fn outer(self, bounds: Rect) -> Rect {
        self.current
            .glide_rect_from(bounds, self.start, self.rest, self.displayed_start)
    }

    pub(crate) fn rect(self, bounds: Rect, endpoints: [Rect; 2]) -> Rect {
        self.current.glide_rect(
            bounds,
            (self.start.0, endpoints[0]),
            (self.rest.0, endpoints[1]),
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ProjectedBox {
    pub(crate) outer: Rect,
    pub(crate) local: Option<TransformSpace>,
    pub(crate) space: ProjectionSpace,
    pub(crate) glide: Option<Glide>,
    pub(crate) snap: Option<PixelSnap>,
    pub(crate) endpoints: [Rect; 2],
}

impl ProjectedBox {
    pub(crate) fn draw_bounds(self) -> Rect {
        self.glide
            .map_or(self.outer, |glide| glide.outer(self.outer))
    }

    pub(crate) fn clip(self, shape: ClipBox) -> ClipBox {
        self.glide.map_or(shape, |glide| {
            shape.with_snapped_bounds(self.draw_bounds(), glide.current)
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectionDomain {
    Border,
    Content,
    Paint,
}

pub(crate) fn snap_world((scale, origin): PixelGrid, world: Affine2d) -> Option<PixelSnap> {
    PixelSnap::with_origin(scale, world, origin)
}

fn clip_overlap(subject: Rect, clip: Rect, closed: bool) -> Option<Rect> {
    if !closed {
        return subject.intersection(clip);
    }
    if ![
        subject.x,
        subject.y,
        subject.width,
        subject.height,
        clip.x,
        clip.y,
        clip.width,
        clip.height,
    ]
    .into_iter()
    .all(f32::is_finite)
    {
        return None;
    }
    let left = subject.x.max(clip.x);
    let top = subject.y.max(clip.y);
    let width = (subject.x + subject.width).min(clip.x + clip.width) - left;
    let height = (subject.y + subject.height).min(clip.y + clip.height) - top;
    (width >= 0.0 && height >= 0.0).then_some(Rect::new(left, top, width, height))
}

fn rounded_corner_geometry(contour: ClipContour<'_>) -> Option<([f64; 4], [f64; 4], [f64; 4])> {
    if contour.radii == [0.0; 4] {
        return None;
    }
    let decode_inset = |bits: u32| {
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
    };
    let [lr, tb] = contour.insets;
    let [left_in, right_in, top_in, bottom_in] = [lr, lr >> 16, tb, tb >> 16].map(decode_inset);
    let horiz = [left_in, right_in, right_in, left_in];
    let vert = [top_in, top_in, bottom_in, bottom_in];
    let rx_raw: [f32; 4] = std::array::from_fn(|i| (contour.radii[i] - horiz[i]).max(0.0));
    let ry_raw: [f32; 4] = std::array::from_fn(|i| (contour.radii[i] - vert[i]).max(0.0));
    let scale = (contour.bounds.width
        / (rx_raw[0] + rx_raw[1])
            .max(rx_raw[2] + rx_raw[3])
            .max(1e-20))
    .min(
        contour.bounds.height
            / (ry_raw[0] + ry_raw[3])
                .max(ry_raw[1] + ry_raw[2])
                .max(1e-20),
    )
    .min(1.0);
    let rx = std::array::from_fn(|i| f64::from(rx_raw[i] * scale));
    let ry = std::array::from_fn(|i| f64::from(ry_raw[i] * scale));
    let x0 = f64::from(contour.bounds.x);
    let y0 = f64::from(contour.bounds.y);
    let x1 = x0 + f64::from(contour.bounds.width);
    let y1 = y0 + f64::from(contour.bounds.height);
    Some((rx, ry, [x0, y0, x1, y1]))
}

fn map_homography_point(relative: Homography2d, [x, y]: [f64; 2]) -> Option<[f64; 2]> {
    let [c0, c1, c2] = relative.0;
    let px = f64::from(c0[0]) * x + f64::from(c1[0]) * y + f64::from(c2[0]);
    let py = f64::from(c0[1]) * x + f64::from(c1[1]) * y + f64::from(c2[1]);
    let pw = f64::from(c0[2]) * x + f64::from(c1[2]) * y + f64::from(c2[2]);
    if !pw.is_finite() || pw == 0.0 {
        return None;
    }
    let mapped = [px / pw, py / pw];
    mapped.into_iter().all(f64::is_finite).then_some(mapped)
}

/// Returns a separating half-plane in anchor-local coordinates if `point` lies outside
/// one of `contour`'s rounded corner ellipses (and therefore strictly outside the contour).
fn separating_rounded_plane(
    point: [f64; 2],
    relative: Homography2d,
    contour: ClipContour<'_>,
    closed: bool,
) -> Option<[f64; 3]> {
    let local = map_homography_point(relative, point)?;
    let check_boundary = |boundary: ClipContour<'_>| -> Option<[f64; 3]> {
        let (rx_arr, ry_arr, [x0, y0, x1, y1]) = rounded_corner_geometry(boundary)?;
        for corner in 0..4 {
            let (rx, ry) = (rx_arr[corner], ry_arr[corner]);
            if rx <= 0.0 || ry <= 0.0 {
                continue;
            }
            let (cx, cy, sign_x, sign_y) = match corner {
                0 => (x0 + rx, y0 + ry, -1.0, -1.0),
                1 => (x1 - rx, y0 + ry, 1.0, -1.0),
                2 => (x1 - rx, y1 - ry, 1.0, 1.0),
                _ => (x0 + rx, y1 - ry, -1.0, 1.0),
            };
            if (local[0] - cx) * sign_x <= 0.0 || (local[1] - cy) * sign_y <= 0.0 {
                continue;
            }
            let qx = (local[0] - cx) / rx;
            let qy = (local[1] - cy) / ry;
            let dist_sq = qx * qx + qy * qy;
            let outside = if closed {
                dist_sq > 1.0 + 1e-12
            } else {
                dist_sq >= 1.0 - 1e-12
            };
            if !outside {
                continue;
            }
            let dist = dist_sq.sqrt();
            let nx = -(qx / dist) / rx;
            let ny = -(qy / dist) / ry;
            let offset = 1.0 - nx * cx - ny * cy;
            let [c0, c1, c2] = relative.0;
            let pw = f64::from(c0[2]) * point[0] + f64::from(c1[2]) * point[1] + f64::from(c2[2]);
            let sign = if pw < 0.0 { -1.0 } else { 1.0 };
            let pull = |col: [f32; 3]| {
                sign * (nx * f64::from(col[0])
                    + ny * f64::from(col[1])
                    + offset * f64::from(col[2]))
            };
            return Some([pull(c0), pull(c1), pull(c2)]);
        }
        None
    };
    check_boundary(contour).or_else(|| contour.outer_boundary().and_then(check_boundary))
}

fn convex_region_overlaps_rounded(
    region: &ConvexRegion<ANCHOR_CLIP_VERTICES>,
    relative: Homography2d,
    contour: ClipContour<'_>,
    closed: bool,
) -> bool {
    let points = region.points();
    if points.is_empty() {
        return false;
    }
    let mut local = [[0.0_f64; 2]; ANCHOR_CLIP_VERTICES];
    let mut len = 0;
    for &point in points {
        let Some(mapped) = map_homography_point(relative, point) else {
            return false;
        };
        local[len] = mapped;
        len += 1;
    }
    let mapped = &local[..len];
    rounded_boundary_overlaps(mapped, contour, closed)
        && contour
            .outer_boundary()
            .is_none_or(|outer| rounded_boundary_overlaps(mapped, outer, closed))
}

fn rounded_boundary_overlaps(points: &[[f64; 2]], contour: ClipContour<'_>, closed: bool) -> bool {
    let Some((rx_arr, ry_arr, [x0, y0, x1, y1])) = rounded_corner_geometry(contour) else {
        return true;
    };
    for corner in 0..4 {
        let rx = rx_arr[corner];
        let ry = ry_arr[corner];
        if rx <= 0.0 || ry <= 0.0 {
            continue;
        }
        let (cx, cy, sign_x, sign_y) = match corner {
            0 => (x0 + rx, y0 + ry, -1.0, -1.0),
            1 => (x1 - rx, y0 + ry, 1.0, -1.0),
            2 => (x1 - rx, y1 - ry, 1.0, 1.0),
            _ => (x0 + rx, y1 - ry, -1.0, 1.0),
        };
        let in_quadrant =
            |&[px, py]: &[f64; 2]| (px - cx) * sign_x >= 0.0 && (py - cy) * sign_y >= 0.0;
        if !points.iter().all(in_quadrant) {
            continue;
        }
        let mut min_dist_sq = f64::INFINITY;
        for index in 0..points.len() {
            let a = points[index];
            let b = points[(index + 1) % points.len()];
            let qa = [(a[0] - cx) / rx, (a[1] - cy) / ry];
            let qb = [(b[0] - cx) / rx, (b[1] - cy) / ry];
            let dx = qb[0] - qa[0];
            let dy = qb[1] - qa[1];
            let len_sq = dx * dx + dy * dy;
            let t = if len_sq > 0.0 {
                ((-qa[0] * dx - qa[1] * dy) / len_sq).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let px = qa[0] + t * dx;
            let py = qa[1] + t * dy;
            min_dist_sq = min_dist_sq.min(px * px + py * py);
        }
        let disjoint = if closed {
            min_dist_sq > 1.0 + 1e-12
        } else {
            min_dist_sq >= 1.0 - 1e-12
        };
        if disjoint {
            return false;
        }
    }
    true
}

fn contour_overlaps(contour: ClipContour<'_>, part: Rect, closed: bool) -> bool {
    if !closed || part.width > 0.0 && part.height > 0.0 {
        return contour.intersects_rect(part);
    }
    let start = [part.x, part.y];
    let end = [part.x + part.width, part.y + part.height];
    if contour.contains(start) || contour.contains(end) {
        return true;
    }
    if start == end {
        return false;
    }
    let expand = |start: f32, extent: f32| {
        if extent == 0.0 {
            (start.next_down(), start.next_up() - start.next_down())
        } else {
            (start, extent)
        }
    };
    let (left, width) = expand(part.x, part.width);
    let (top, height) = expand(part.y, part.height);
    contour.intersects_rect(Rect::new(left, top, width, height))
}

fn projected_clip(view: Rect, contour: ClipContour<'_>, space: TransformSpace) -> Option<Rect> {
    if contour.is_empty() {
        return None;
    }
    if contour.axes == [true; 2] {
        return view.intersection(space.contour_bounds(contour)?);
    }
    if let Some(affine) = space.snap_affine() {
        let bounds = contour.coarse_bounds(affine);
        if bounds != ClipContour::UNBOUNDED {
            return view.intersection(bounds);
        }
    }

    view.intersection(clip_plane_to_contour(
        view,
        Homography2d::IDENTITY,
        contour,
        space,
    )?)
}

fn clip_plane_to_contour(
    rect: Rect,
    plane: Homography2d,
    contour: ClipContour<'_>,
    space: TransformSpace,
) -> Option<Rect> {
    if contour.is_empty() {
        return None;
    }
    let into_contour = space.homography().inverse()?.compose(plane);
    clip_mapped_rect(
        rect,
        into_contour,
        contour.bounds,
        contour.axes,
        &mapped_depth_planes(plane, into_contour),
    )
}

fn mapped_depth_planes(source: Homography2d, relative: Homography2d) -> [[f64; 3]; 3] {
    let divisor = relative.0.map(|column| f64::from(column[2]));
    let source_depth = source.0.map(|column| f64::from(column[2]));
    let [x, y, w] = source_depth;
    // The contour's forward w is surface_depth / divisor. The divisor can be
    // arbitrarily small on the visible side of the contour's plane.
    [
        [x, y, w - NEAR_W],
        divisor,
        std::array::from_fn(|i| source_depth[i] - NEAR_W * divisor[i]),
    ]
}

/// Bounds the part of a local rectangle that projects into a surface rectangle.
/// Clipping in the local plane keeps the forward near plane and handles views that cross a horizon.
pub(crate) fn clip_projected_rect(rect: Rect, plane: Homography2d, view: Rect) -> Option<Rect> {
    let [x, y, w] = plane.0.map(|column| f64::from(column[2]));
    clip_mapped_rect(rect, plane, view, [true; 2], &[[x, y, w - NEAR_W]])
}

pub(crate) fn map_rect_between_planes(
    rect: Rect,
    source: Homography2d,
    destination: Homography2d,
) -> Option<Rect> {
    let relative = destination.inverse()?.compose(source);
    let [source_near, _, destination_near] = mapped_depth_planes(source, relative);
    let mut region = ConvexRegion::<6>::from_rect(rect)?;
    let near_planes = [source_near, destination_near];
    for plane in near_planes {
        region.clip(plane).ok()?;
    }
    if !region.inside_depths(&near_planes) {
        return None;
    }
    let matrix = relative.0.map(|column| column.map(f64::from));
    region.bounds(|[x, y]| {
        let [horizontal, vertical, w] =
            std::array::from_fn(|axis| matrix[0][axis] * x + matrix[1][axis] * y + matrix[2][axis]);
        // A positive divisor keeps points on the visible side of both planes.
        (w.is_finite() && w > 0.0).then(|| [horizontal / w, vertical / w])
    })
}

fn clip_mapped_rect(
    rect: Rect,
    projection: Homography2d,
    clip: Rect,
    axes: [bool; 2],
    depths: &[[f64; 3]],
) -> Option<Rect> {
    let mut region = ConvexRegion::<11>::from_rect(rect)?;
    for plane in depths
        .iter()
        .copied()
        .chain(rect_planes(projection, clip, axes))
    {
        region.clip(plane).ok()?;
    }
    if !region.inside_depths(depths) {
        return None;
    }
    region.bounds(Some)
}

fn rect_planes(
    projection: Homography2d,
    clip: Rect,
    axes: [bool; 2],
) -> impl Iterator<Item = [f64; 3]> {
    let divisor = projection.0.map(|column| f64::from(column[2]));
    let edges = [[clip.x, clip.width], [clip.y, clip.height]];
    axes.into_iter()
        .enumerate()
        .filter(|&(_, clips)| clips)
        .flat_map(move |(axis, _)| {
            let [min, size] = edges[axis].map(f64::from);
            let pos = projection.0.map(|column| f64::from(column[axis]));
            [
                std::array::from_fn(|i| pos[i] - min * divisor[i]),
                std::array::from_fn(|i| (min + size) * divisor[i] - pos[i]),
            ]
        })
}

fn plane_distance([nx, ny, offset]: [f64; 3], [x, y]: [f64; 2]) -> f64 {
    nx * x + ny * y + offset
}

struct ConvexRegion<const CAPACITY: usize> {
    vertices: [[f64; 2]; CAPACITY],
    len: usize,
}

enum ClipPlaneError {
    NonFinite,
    Capacity,
}

impl<const CAPACITY: usize> ConvexRegion<CAPACITY> {
    fn from_rect(rect: Rect) -> Option<Self> {
        let [left, top, width, height] = [rect.x, rect.y, rect.width, rect.height].map(f64::from);
        if ![left, top, width, height].into_iter().all(f64::is_finite)
            || width < 0.0
            || height < 0.0
        {
            return None;
        }
        let (right, bottom) = (left + width, top + height);
        let mut vertices = [[0.0; 2]; CAPACITY];
        vertices.get_mut(..4)?.copy_from_slice(&[
            [left, top],
            [right, top],
            [right, bottom],
            [left, bottom],
        ]);
        Some(Self { vertices, len: 4 })
    }

    fn points(&self) -> &[[f64; 2]] {
        &self.vertices[..self.len]
    }

    fn clip(&mut self, plane: [f64; 3]) -> Result<(), ClipPlaneError> {
        let Some(&last) = self.points().last() else {
            return Ok(());
        };
        if !plane.into_iter().all(f64::is_finite) {
            return Err(ClipPlaneError::NonFinite);
        }
        let distance = |point| plane_distance(plane, point);
        let mut from = last;
        let mut start = distance(from);
        let mut clipped = [[0.0; 2]; CAPACITY];
        let mut count = 0;
        for &to in self.points() {
            let end = distance(to);
            if start < 0.0 && end > 0.0 || start > 0.0 && end < 0.0 {
                let weight = start / (start - end);
                *clipped.get_mut(count).ok_or(ClipPlaneError::Capacity)? = [
                    from[0] + weight * (to[0] - from[0]),
                    from[1] + weight * (to[1] - from[1]),
                ];
                count += 1;
            }
            if end >= 0.0 {
                *clipped.get_mut(count).ok_or(ClipPlaneError::Capacity)? = to;
                count += 1;
            }
            from = to;
            start = end;
        }
        self.vertices = clipped;
        self.len = count;
        Ok(())
    }

    fn fan_section(&self, vertices: &[[f64; 2]]) -> Option<Self> {
        let len = 1 + vertices.len();
        let mut section = [[0.0; 2]; CAPACITY];
        *section.first_mut()? = *self.points().first()?;
        section.get_mut(1..len)?.copy_from_slice(vertices);
        Some(Self {
            vertices: section,
            len,
        })
    }

    fn inside_depths(&self, depths: &[[f64; 3]]) -> bool {
        depths.iter().all(|&plane| {
            self.points()
                .iter()
                .any(|&vertex| plane_distance(plane, vertex) > 0.0)
        })
    }

    fn overlaps(&self, closed: bool) -> bool {
        let Some((&[x, y], rest)) = self.points().split_first() else {
            return false;
        };
        closed
            || rest.windows(2).any(|pair| {
                let [[ax, ay], [bx, by]] = [pair[0], pair[1]];
                (ax - x) * (by - y) != (ay - y) * (bx - x)
            })
    }

    fn bounds(&self, mut map: impl FnMut([f64; 2]) -> Option<[f64; 2]>) -> Option<Rect> {
        let mut min = [f64::INFINITY; 2];
        let mut max = [f64::NEG_INFINITY; 2];
        for &vertex in self.points() {
            for (axis, value) in map(vertex)?.into_iter().enumerate() {
                if !value.is_finite() {
                    return None;
                }
                min[axis] = min[axis].min(value);
                max[axis] = max[axis].max(value);
            }
        }
        let [x, y, width, height] =
            [min[0], min[1], max[0] - min[0], max[1] - min[1]].map(|value| value as f32);
        [x, y, width, height, x + width, y + height]
            .into_iter()
            .all(f32::is_finite)
            .then_some(Rect::new(x, y, width, height))
    }
}

fn contour_planes(
    projection: Homography2d,
    contour: ClipContour<'_>,
) -> impl Iterator<Item = [f64; 3]> {
    let polygon = contour.polygon();
    let linear_box = polygon
        .is_none()
        .then(|| rect_planes(projection, contour.bounds, contour.axes));
    let polygon_edges = polygon.into_iter().flat_map(move |polygon| {
        polygon.planes().iter().map(move |plane| {
            let [nx, ny, offset] = plane.map(f64::from);
            projection.0.map(|column| {
                let [x, y, w] = column.map(f64::from);
                -(nx * x + ny * y + offset * w)
            })
        })
    });
    linear_box.into_iter().flatten().chain(polygon_edges)
}

const ANCHOR_CLIP_VERTICES: usize = 64;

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

    pub(crate) fn project_box(
        &self,
        id: NodeId,
        bounds: Rect,
        parent: ProjectionSpace,
        grid: Option<PixelGrid>,
        domain: Option<ProjectionDomain>,
    ) -> ProjectedBox {
        let project = |flip, translation| {
            domain.map_or((bounds, None), |domain| {
                self.project_sample(id, bounds, flip, translation, domain)
            })
        };
        let (outer, local) = project(self.motion.flips.projection(id, bounds), [0.0; 2]);
        let world = local.map_or(parent.world, |local| parent.world.compose(local));
        let flips = domain.and_then(|_| self.motion.flips.endpoints(id, bounds));
        let translation = domain.and_then(|_| self.translation_motion_endpoints(id));
        let endpoints = (flips.is_some() || translation.is_some() || parent.endpoints.is_some())
            .then(|| {
                let parents = parent.endpoints.unwrap_or([parent.world; 2]);
                let flips = flips.map_or([self.motion.flips.projection(id, bounds); 2], |ends| {
                    ends.map(Some)
                });
                let translation = translation.unwrap_or_default();
                std::array::from_fn(|i| {
                    let (bounds, local) = project(flips[i], translation[i]);
                    (
                        bounds,
                        local.map_or(parents[i], |local| parents[i].compose(local)),
                    )
                })
            });
        let snap_at = |world: TransformSpace| snap_world(grid?, world.snap_affine()?);
        let pixel = snap_at(world);
        let glide = endpoints.and_then(|[(start, from), (rest, to)]| {
            let displayed_start = (flips.is_some() || translation.is_some())
                .then(|| {
                    self.motion
                        .glide_starts
                        .get(&id)
                        .filter(|snapshot| Some(snapshot.grid) == grid)
                        .map(|snapshot| snapshot.apply(start))
                })
                .flatten();
            Some(Glide {
                current: pixel?,
                start: (snap_at(from)?, start),
                rest: (snap_at(to)?, rest),
                displayed_start,
            })
        });
        ProjectedBox {
            outer,
            local,
            space: ProjectionSpace {
                world,
                endpoints: endpoints.map(|ends| ends.map(|(_, world)| world)),
                ..parent
            },
            glide,
            snap: pixel.filter(|_| glide.is_none()),
            endpoints: endpoints.map_or([outer; 2], |ends| ends.map(|(bounds, _)| bounds)),
        }
    }

    fn project_sample(
        &self,
        id: NodeId,
        bounds: Rect,
        flip: Option<FlipProjection>,
        translation: [f32; 2],
        domain: ProjectionDomain,
    ) -> PaintProjection {
        let geometry = self.project_bounds(
            id,
            bounds,
            self.layer_projections.get(id),
            flip,
            translation,
            domain,
        );
        let space = if domain == ProjectionDomain::Paint {
            self.with_paint_transform(id, bounds, geometry)
        } else {
            geometry
        };
        (
            flip.map_or(bounds, |flip| flip.redraw_bounds(bounds)),
            space,
        )
    }

    fn with_paint_transform(
        &self,
        id: NodeId,
        bounds: Rect,
        geometry: Option<TransformSpace>,
    ) -> Option<TransformSpace> {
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
        let (sample, _) =
            self.projected_surface_box(id, ProjectionDomain::Paint, self.screen_snap(id))?;
        sample.space.world.bounds(sample.draw_bounds())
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
        if old != local {
            if self.motion.flips.contains(id) {
                self.retain_glide_start(id);
            } else if self.translation_motion_endpoints(id).is_none() {
                self.motion.glide_starts.remove(&id);
            }
        }
        if !self.spatial.write(id, local) {
            return false;
        }
        self.mark_subtree_paint(id);
        self.layout_transition_changed(id, old, local);
        if (old.width, old.height) == (local.width, local.height) {
            self.mark_semantic_geometry(id);
        } else {
            self.mark_semantics(id);
        }
        true
    }

    pub(crate) fn retain_glide_start(&mut self, id: NodeId) {
        let snapshot = self.screen_snap(id).and_then(|grid| {
            let (sample, _) =
                self.projected_surface_box(id, ProjectionDomain::Paint, Some(grid))?;
            let shown = sample.glide?.outer(sample.outer);
            let raw = sample.outer;
            let [dx, dy] = [shown.x - raw.x, shown.y - raw.y];
            Some(GlideStart {
                grid,
                edges: [
                    dx,
                    dx + shown.width - raw.width,
                    dy,
                    dy + shown.height - raw.height,
                ],
            })
        });
        if let Some(snapshot) = snapshot {
            self.motion.glide_starts.insert(id, snapshot);
        } else {
            self.motion.glide_starts.remove(&id);
        }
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
        #[cfg(test)]
        tests::PARENT_SPACE_VISITS.set(tests::PARENT_SPACE_VISITS.get() + 1);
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

    pub(crate) fn content_parent_space(
        &self,
        id: NodeId,
        parent: Option<NodeId>,
    ) -> Option<TransformSpace> {
        self.parent_space_with(id, parent, |tree, node, bounds| {
            tree.project_sample(
                node,
                bounds,
                tree.motion.flips.projection(node, bounds),
                [0.0; 2],
                ProjectionDomain::Content,
            )
            .1
        })
    }

    pub(crate) fn scrolled_space(&self, id: NodeId, world: TransformSpace) -> TransformSpace {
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
        Some(
            self.scrolled_space(id, self.compute_world_space(id, ProjectionDomain::Content)?)
                .homography(),
        )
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
        self.cached_world_space(id)
            .or_else(|| self.compute_world_space(id, ProjectionDomain::Border))
    }

    fn cached_world_space(&self, id: NodeId) -> Option<TransformSpace> {
        if self.spatial.dirty_transforms {
            return None;
        }
        self.spatial.transformed.get(id).copied()
    }

    fn compute_world_space(&self, id: NodeId, domain: ProjectionDomain) -> Option<TransformSpace> {
        let mut world = TransformSpace::IDENTITY;
        let mut node = id;
        let mut remaining = self.len();
        loop {
            remaining = remaining.checked_sub(1)?;
            let parent = self.route_parent(node);
            let edge = if node == id && domain == ProjectionDomain::Border {
                self.parent_space(node, parent)?
            } else {
                self.content_parent_space(node, parent)?
            };
            world = edge.compose(world);
            if let Some(parent) = parent {
                world = self
                    .scrolled_space(parent, TransformSpace::IDENTITY)
                    .compose(world);
                node = parent;
            } else if let Some(panel) = self.portal_parent(node) {
                node = panel;
            } else {
                return Some(world);
            }
        }
    }

    pub(crate) fn projected_surface_box(
        &self,
        id: NodeId,
        domain: ProjectionDomain,
        grid: Option<PixelGrid>,
    ) -> Option<(ProjectedBox, ProjectionSpace)> {
        let root = self.routed_root(id);
        let base = self.portal_space(root).map_or_else(
            || {
                self.portal_parent(root)
                    .and_then(|panel| self.world_space(panel))
                    .unwrap_or(TransformSpace::IDENTITY)
            },
            |(world, _)| world,
        );
        let mut result = None;
        self.visit_projected_ancestry(
            id,
            ProjectionSpace::new(base),
            grid,
            domain,
            |node, sample, parent| {
                if node == id {
                    result = Some((sample, parent));
                }
                Some(())
            },
        )?;
        result
    }

    fn visit_projected_ancestry(
        &self,
        id: NodeId,
        base: ProjectionSpace,
        grid: Option<PixelGrid>,
        domain: ProjectionDomain,
        mut visit: impl FnMut(NodeId, ProjectedBox, ProjectionSpace) -> Option<()>,
    ) -> Option<()> {
        let path: smallvec::SmallVec<[NodeId; 32]> = self.ancestors(id).collect();
        let mut parent = base;
        let mut origin = None;
        for node in path.into_iter().rev() {
            #[cfg(test)]
            tests::PARENT_SPACE_VISITS.set(tests::PARENT_SPACE_VISITS.get() + 1);
            let bounds = match origin {
                Some(origin) => self
                    .exit_snapshot_bounds(node)
                    .or_else(|| Some(self.local_bounds(node)?.translated(origin)))?,
                None => self.bounds(node)?,
            };
            let sample = self.project_box(node, bounds, parent, grid, Some(domain));
            visit(node, sample, parent)?;
            origin = Some([bounds.x, bounds.y]);
            parent = self.scroll_projection(node, sample.space);
        }
        Some(())
    }

    pub(crate) fn scroll_projection(&self, id: NodeId, space: ProjectionSpace) -> ProjectionSpace {
        let scroll = self.visual_scroll_offset(id);
        if scroll == [0.0; 2] {
            space
        } else {
            space.compose(TransformSpace::Affine(Affine2d::translation(
                scroll.map(|px| -px),
            )))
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
            if let Some(world) = self.compute_world_space(id, ProjectionDomain::Border) {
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
        self.project_bounds(
            id,
            bounds,
            projection,
            self.motion.flips.projection(id, bounds),
            [0.0; 2],
            ProjectionDomain::Border,
        )
    }

    // A paint sample adds endpoint translation before the optional paint-only effect.
    // Spatial border mappings retain the final layout box as their input domain.
    fn project_bounds(
        &self,
        id: NodeId,
        bounds: Rect,
        projection: Option<&crate::tree::LayerProjection>,
        flip: Option<FlipProjection>,
        translation: [f32; 2],
        domain: ProjectionDomain,
    ) -> Option<TransformSpace> {
        let sticky = self.sticky_offset(id);
        let offset = projection.map_or([0.0; 2], |projection| projection.offset);
        let offset = std::array::from_fn(|axis| offset[axis] + sticky[axis] + translation[axis]);
        let placement =
            (offset != [0.0; 2]).then(|| TransformSpace::Affine(Affine2d::translation(offset)));
        let displayed = flip.map_or(bounds, |flip| flip.bounds);
        let local = self
            .presentation_transform(id, projection)
            .map(|transform| {
                if transform.is_affine() {
                    TransformSpace::Affine(transform.affine(displayed))
                } else {
                    TransformSpace::Projective(transform.matrix4(displayed))
                }
            });
        let local = flip.map_or(local, |flip| {
            let resize =
                TransformSpace::Affine(flip.affine(bounds, domain != ProjectionDomain::Border));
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

    pub(crate) fn content_to_surface(&self, id: NodeId) -> Option<TransformSpace> {
        if !self.has_visual_transforms() {
            return Some(TransformSpace::IDENTITY);
        }
        let bounds = self.bounds(id)?;
        Some(
            self.compute_world_space(id, ProjectionDomain::Content)?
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
        self.visual_rect(id, Rect::new(0.0, 0.0, bounds.width, bounds.height))
    }

    /// Projects a node-local rectangle into surface coordinates, clipped to the camera's front half-space.
    pub fn visual_rect(&self, id: NodeId, local: Rect) -> Option<Rect> {
        if self
            .surface_ancestors(id)
            .any(|node| self.layers.is_placement_hidden(node))
        {
            return None;
        }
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
        snap_world(self.screen_snap(id)?, world)
    }

    pub(crate) fn clip_in_surface(&self, id: NodeId) -> Option<Rect> {
        self.clip_in_surface_except(id, |_| false)
    }

    pub(crate) fn clip_in_surface_except(
        &self,
        id: NodeId,
        except: impl Fn(NodeId) -> bool,
    ) -> Option<Rect> {
        self.clip_surface_rect(id, ClipContour::UNBOUNDED, false, except, |_, _| true)
    }

    /// Bounds the collision viewport after projecting each ancestor contour into its plane.
    /// A missing transform uses surface coordinates. A missing result indicates no visible area.
    pub(crate) fn clip_in_plane(
        &self,
        id: NodeId,
        viewport: Rect,
        plane_to_surface: Option<Homography2d>,
    ) -> Option<Rect> {
        viewport.intersection(viewport)?;
        let mut clip = viewport;
        self.visit_clip_contours(
            id,
            false,
            |_| false,
            |contour, world| {
                clip = if let Some(plane) = plane_to_surface {
                    clip_plane_to_contour(clip, plane, contour, world)?.intersection(clip)?
                } else {
                    projected_clip(clip, contour, world)?
                };
                Some(())
            },
        )?;
        Some(clip)
    }

    fn clip_surface_rect(
        &self,
        id: NodeId,
        mut clip: Rect,
        closed: bool,
        except: impl Fn(NodeId) -> bool,
        mut intersects: impl FnMut(ClipContour<'_>, TransformSpace) -> bool,
    ) -> Option<Rect> {
        self.visit_clip_contours(id, true, except, |contour, world| {
            clip = clip_overlap(clip, world.contour_bounds(contour)?, closed)?;
            intersects(contour, world).then_some(())
        })?;
        Some(clip)
    }

    fn visit_clip_contours(
        &self,
        id: NodeId,
        clip_to_portal_viewport: bool,
        except: impl Fn(NodeId) -> bool,
        mut visit: impl FnMut(ClipContour<'_>, TransformSpace) -> Option<()>,
    ) -> Option<()> {
        self.local_bounds(id)?;
        let root = self.routed_root(id);
        if let Some(map) = self.surface_mapping(id).filter(|map| map.has_letterbox()) {
            let [width, height] = map.logical_size();
            let view = ClipBox::rect(Rect::new(0.0, 0.0, width, height));
            visit(view.resolve(None), TransformSpace::IDENTITY)?;
        }
        let portal = self.portal_space(root);
        if let Some((space, panel)) = portal {
            if clip_to_portal_viewport {
                let view = ClipBox::rect(self.placement_viewport(self.layer_surface(root)?)?);
                visit(view.resolve(None), TransformSpace::IDENTITY)?;
            }
            if let Some(panel) = panel {
                visit(panel.resolve(self.space_snap(root, space)), space)?;
            }
        }
        let Some(deepest_clip) = self.ancestors(id).find(|&node| {
            self.styles.box_clip_path(node).is_some()
                || node != id && self.styles.clip_axes(node) != [false; 2]
        }) else {
            return Some(());
        };
        let base = match (portal, self.portal_parent(root)) {
            (Some((space, _)), _) => space,
            (None, Some(panel)) => self.world_space(panel)?,
            (None, None) => TransformSpace::IDENTITY,
        };
        self.visit_projected_ancestry(
            deepest_clip,
            ProjectionSpace::new(base),
            self.screen_snap(id),
            ProjectionDomain::Content,
            |node, sample, _| {
                if except(node) {
                    return Some(());
                }
                let world = sample.space.world;
                if let Some(authored) = self.styles.box_clip_path(node) {
                    let polygon = authored.resolve(sample.draw_bounds())?;
                    visit(polygon.contour(), world)?;
                }
                if node != id
                    && let Some(shape) = self.child_clip_shape(node, sample.outer)
                {
                    visit(sample.clip(shape).resolve(sample.snap), world)?;
                }
                Some(())
            },
        )?;
        Some(())
    }

    pub(crate) fn visible_anchor_rect(
        &self,
        id: NodeId,
        bounds: Rect,
        viewport: Rect,
    ) -> Option<Rect> {
        let transform = self.node_to_surface(id)?;
        let closed = bounds.width == 0.0 || bounds.height == 0.0;
        if closed {
            viewport.intersection(viewport)?;
        }
        let point = bounds.width == 0.0 && bounds.height == 0.0;
        let projected = if point {
            let [left, top] = transform.point([bounds.x, bounds.y])?;
            Rect::new(left, top, 0.0, 0.0)
        } else {
            transform.bounds(bounds)?
        };
        let bounds_in_view = clip_overlap(projected, viewport, closed)?;
        let shaped = |contour: ClipContour<'_>, world| {
            world != TransformSpace::IDENTITY
                || contour.radii != [0.0; 4]
                || contour.polygon().is_some()
        };
        let mut needs_precision = false;
        let mut has_polygon = false;
        let mut has_rounding = false;
        let clipped = self.clip_surface_rect(
            id,
            bounds_in_view,
            closed,
            |_| false,
            |contour, world| {
                needs_precision |= shaped(contour, world);
                has_polygon |= contour.polygon().is_some();
                has_rounding |= contour.radii != [0.0; 4];
                true
            },
        )?;
        if !needs_precision {
            return Some(clipped);
        }
        if has_polygon && !point {
            let projection = transform.homography();
            let [x, y, w] = projection.0.map(|column| f64::from(column[2]));
            let near = [x, y, w - NEAR_W];
            let mut region = ConvexRegion::from_rect(bounds)?;
            for plane in std::iter::once(near).chain(rect_planes(projection, clipped, [true; 2])) {
                region.clip(plane).ok()?;
            }
            return (region.inside_depths(&[near])
                && self.polygonal_anchor_overlap(id, projection, region, 0, closed, has_rounding))
            .then_some(clipped);
        }
        self.clip_surface_rect(
            id,
            clipped,
            closed,
            |_| false,
            |contour, world| {
                if !shaped(contour, world) {
                    return true;
                }
                if point {
                    return world
                        .unproject([projected.x, projected.y])
                        .is_some_and(|local| contour.contains(local));
                }
                let part = match (world.affine(), transform.affine()) {
                    (Some(world), Some(transform)) => world.inverse(1e-6).and_then(|inverse| {
                        clip_overlap(
                            inverse.bounds(clipped),
                            inverse.compose(transform).bounds(bounds),
                            closed,
                        )
                    }),
                    _ => {
                        let world = world.homography();
                        map_rect_between_planes(bounds, transform.homography(), world)
                            .and_then(|local| clip_projected_rect(local, world, clipped))
                    }
                };
                part.is_some_and(|part| contour_overlaps(contour, part, closed))
            },
        )
    }

    fn polygonal_anchor_overlap(
        &self,
        id: NodeId,
        projection: Homography2d,
        mut region: ConvexRegion<ANCHOR_CLIP_VERTICES>,
        skip: usize,
        closed: bool,
        has_rounding: bool,
    ) -> bool {
        let mut index = 0;
        let mut overflow = None;
        let visible = self.visit_clip_contours(
            id,
            true,
            |_| false,
            |contour, world| {
                let relative = world.homography().inverse()?.compose(projection);
                let depths = mapped_depth_planes(projection, relative);
                for plane in depths.into_iter().chain(contour_planes(relative, contour)) {
                    if index >= skip {
                        match region.clip(plane) {
                            Ok(()) => {}
                            Err(ClipPlaneError::Capacity) => {
                                overflow = Some(index);
                                return None;
                            }
                            Err(ClipPlaneError::NonFinite) => return None,
                        }
                    }
                    index += 1;
                }
                (region.overlaps(closed) && region.inside_depths(&depths)).then_some(())
            },
        );
        if visible.is_some() {
            if !has_rounding {
                return true;
            }
            // Fast single-contour reject, followed by convex cutting-plane refinement so
            // multiple rounded ancestors must share a single common visible point.
            let mut active = region;
            for _ in 0..16 {
                let mut rounded_count = 0usize;
                let all_overlap = self
                    .visit_clip_contours(
                        id,
                        true,
                        |_| false,
                        |contour, world| {
                            if contour.polygon().is_some() || contour.radii == [0.0; 4] {
                                return Some(());
                            }
                            rounded_count += 1;
                            let relative = world.homography().inverse()?.compose(projection);
                            convex_region_overlaps_rounded(&active, relative, contour, closed)
                                .then_some(())
                        },
                    )
                    .is_some();
                if !all_overlap {
                    return false;
                }
                if rounded_count <= 1 {
                    return true;
                }
                let pts = active.points();
                if pts.is_empty() {
                    return false;
                }
                let inv_n = 1.0 / (pts.len() as f64);
                let centroid = [
                    pts.iter().map(|p| p[0]).sum::<f64>() * inv_n,
                    pts.iter().map(|p| p[1]).sum::<f64>() * inv_n,
                ];
                let mut separator = None;
                let _ = self.visit_clip_contours(
                    id,
                    true,
                    |_| false,
                    |contour, world| {
                        if contour.polygon().is_some() || contour.radii == [0.0; 4] {
                            return Some(());
                        }
                        let relative = world.homography().inverse()?.compose(projection);
                        if let Some(plane) =
                            separating_rounded_plane(centroid, relative, contour, closed)
                        {
                            separator = Some(plane);
                            return None;
                        }
                        Some(())
                    },
                );
                let Some(plane) = separator else {
                    return true;
                };
                if active.clip(plane).is_err() || !active.overlaps(closed) {
                    return false;
                }
            }
            return true;
        }
        let Some(skip) = overflow else {
            return false;
        };
        let points = region.points();
        let middle = points.len() / 2;
        [&points[1..=middle], &points[middle..]]
            .into_iter()
            .any(|section| {
                region.fan_section(section).is_some_and(|region| {
                    self.polygonal_anchor_overlap(
                        id,
                        projection,
                        region,
                        skip,
                        closed,
                        has_rounding,
                    )
                })
            })
    }

    pub(crate) fn visible_rect(&self, id: NodeId, bounds: Rect) -> Option<Rect> {
        self.node_to_surface(id)?
            .bounds(bounds)?
            .intersection(self.clip_in_surface(id)?)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::{NodeKind, NodeStyle, Transform2d, layout::Overflow};

    thread_local! {
        pub(super) static PARENT_SPACE_VISITS: Cell<usize> = const { Cell::new(0) };
    }

    #[test]
    fn deep_clips_compose_uncached_ancestor_spaces_linearly() {
        for depth in [20, 70] {
            let mut tree = UiTree::new();
            let clip_style = NodeStyle::default().with(|style| style.clip_children = true);
            let root = tree.spawn(NodeKind::Box, clip_style.clone());
            let extent = 3.0 * depth as f32 + 4.0;
            tree.set_bounds(root, Rect::new(0.0, 0.0, extent, extent));
            let mut ancestor = root;
            for level in 1..depth {
                ancestor = tree
                    .spawn_child(ancestor, NodeKind::Box, clip_style.clone())
                    .unwrap();
                let origin = 2.0 * level as f32;
                tree.set_bounds(ancestor, Rect::new(origin, origin, extent, extent));
                tree.set_transform(
                    ancestor,
                    Transform2d {
                        translate: [1.0; 2],
                        ..Default::default()
                    },
                )
                .unwrap();
            }
            let anchor = tree
                .spawn_child(ancestor, NodeKind::Box, NodeStyle::default())
                .unwrap();
            let origin = 2.0 * depth as f32;
            let bounds = Rect::new(origin, origin, 40.0, 40.0);
            tree.set_bounds(anchor, bounds);
            tree.refresh_affines();
            tree.set_transform(
                root,
                Transform2d {
                    translate: [2.0; 2],
                    ..Default::default()
                },
            )
            .unwrap();
            assert!(tree.spatial.dirty_transforms);

            PARENT_SPACE_VISITS.set(0);
            let viewport = Rect::new(0.0, 0.0, 400.0, 400.0);
            let offset = 3.0 * depth as f32 + 1.0;
            assert_eq!(
                tree.visible_anchor_rect(anchor, bounds, viewport),
                Some(Rect::new(offset, offset, 5.0, 5.0)),
            );
            let visits = PARENT_SPACE_VISITS.get();
            assert!(
                (depth..=3 * (depth + 1)).contains(&visits),
                "{visits} visits"
            );
        }
    }

    #[test]
    fn visible_anchor_accepts_carets_but_not_area_only_touching_an_edge() {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| style.clip_children = true),
        );
        tree.set_bounds(root, Rect::new(0.0, 0.0, 50.0, 40.0));
        tree.set_transform(
            root,
            Transform2d {
                translate: [5.0, 0.0],
                ..Default::default()
            },
        )
        .unwrap();
        let anchor = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let viewport = Rect::new(0.0, 0.0, 55.0, 80.0);
        for (bounds, visible) in [
            (
                Rect::new(20.0, 12.0, 0.0, 8.0),
                Some(Rect::new(25.0, 12.0, 0.0, 8.0)),
            ),
            (
                Rect::new(50.0, 38.0, 0.0, 4.0),
                Some(Rect::new(55.0, 38.0, 0.0, 2.0)),
            ),
            (
                Rect::new(50.0, 40.0, 0.0, 0.0),
                Some(Rect::new(55.0, 40.0, 0.0, 0.0)),
            ),
            (Rect::new(50.0, 38.0, 2.0, 2.0), None),
            (Rect::new(51.0, 38.0, 0.0, 1.0), None),
        ] {
            tree.set_bounds(anchor, bounds);
            assert_eq!(tree.visible_anchor_rect(anchor, bounds, viewport), visible);
        }
    }

    #[test]
    fn clip_in_plane_projects_the_strip_before_intersecting_the_viewport() {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| style.overflow_x = Overflow::Clip),
        );
        tree.set_bounds(root, Rect::new(0.0, 0.0, 40.0, 30.0));
        tree.set_transform(
            root,
            Transform2d {
                origin: [0.0; 2],
                rotation: std::f32::consts::FRAC_PI_4,
                ..Default::default()
            },
        )
        .unwrap();
        let anchor = tree
            .spawn_child(root, NodeKind::Box, NodeStyle::default())
            .unwrap();
        let plane = tree.world_homography(root).unwrap();
        let viewport = Rect::new(-10.0, -100.0, 80.0, 200.0);
        assert_eq!(tree.clip_in_surface(anchor), Some(ClipContour::UNBOUNDED));
        let surface_clip = tree
            .clip_in_plane(anchor, Rect::new(0.0, 0.0, 100.0, 100.0), None)
            .unwrap();
        let diagonal = 40.0 * std::f32::consts::SQRT_2;
        assert_eq!((surface_clip.x, surface_clip.y), (0.0, 0.0));
        assert!(
            (surface_clip.width - diagonal).abs() < 1e-4,
            "{surface_clip:?}"
        );
        assert!(
            (surface_clip.height - diagonal).abs() < 1e-4,
            "{surface_clip:?}"
        );
        assert_eq!(
            tree.clip_in_plane(root, viewport, Some(plane)),
            Some(viewport),
        );
        let clip = tree.clip_in_plane(anchor, viewport, Some(plane)).unwrap();
        assert!(clip.x.abs() < 1e-4, "{clip:?}");
        assert!((clip.width - 40.0).abs() < 1e-4, "{clip:?}");
        assert_eq!((clip.y, clip.height), (viewport.y, viewport.height));
        assert_eq!(
            tree.clip_in_plane(anchor, Rect::new(-20.0, -100.0, 10.0, 200.0), Some(plane),),
            None,
        );
    }
}
#[test]
fn viewport_crossing_an_inverse_horizon_keeps_the_visible_local_slice() {
    let plane = Homography2d([[1.0, 0.0, 1.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    let local = Rect::new(0.0, 0.0, 4.0, 2.0);
    let view = Rect::new(0.5, 0.0, 1.0, 1.0);
    assert_eq!(
        clip_projected_rect(local, plane, view),
        Some(Rect::new(1.0, 0.0, 3.0, 2.0))
    );
}
