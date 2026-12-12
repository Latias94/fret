//! Feathered, indexed stroke geometry for dynamic canvas layers.

use std::ops::{ControlFlow, Range};

use fret_render::{Color, DrawList, MaterialId, Rect, StrokeLineCap, StrokeLineJoin};

use super::geometry::{Bounds, Wide, distance, lerp, tolerance_or_default, wide};
use super::{FlattenedEdge, GradientRamp, VectorPath};

mod strip;
#[cfg(test)]
mod tests;
use strip::Strip;

/// Packed XY and premultiplied linear RGBA. The upload format is always little endian.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StrokeVertex {
    /// Vertex position in path-local coordinates.
    pub position: [f32; 2],
    /// Linear color premultiplied by alpha and antialiasing coverage.
    pub color: [f32; 4],
}

impl StrokeVertex {
    /// Number of bytes per packed vertex in the upload buffer.
    pub const BYTE_SIZE: usize = 24;

    /// Serializes the position and color into the GPU upload format.
    pub fn to_bytes(self) -> [u8; Self::BYTE_SIZE] {
        let mut bytes = [0; Self::BYTE_SIZE];
        for (dest, value) in bytes
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(self.position.into_iter().chain(self.color))
        {
            *dest = value.to_le_bytes();
        }
        bytes
    }
}

const _: () = assert!(size_of::<StrokeVertex>() == StrokeVertex::BYTE_SIZE);

/// Source of color along the centerline of a tessellated stroke.
#[derive(Debug, Clone, Copy)]
pub enum StrokePaint<'ramp> {
    /// The same straight linear RGBA tint throughout the stroke.
    Solid(Color),
    /// Blend in premultiplied linear RGBA along the cumulative centerline.
    Gradient {
        /// Color at the beginning of the path.
        start: Color,
        /// Color at the end of the path.
        end: Color,
    },
    /// Samples a caller-supplied ramp at the normalized distance along the path.
    Ramp(&'ramp GradientRamp),
}

/// Repeating longitudinal dash pattern in path units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StrokeDash {
    /// Length of each visible dash, which must be positive.
    pub dash_len: f32,
    /// Length of each gap, which may be zero.
    pub gap_len: f32,
    /// Distance already traversed in the pattern at the start of the path.
    pub phase: f32,
}

/// Geometry and paint settings for [`StrokeMesh::append_path`].
#[derive(Debug, Clone, Copy)]
pub struct StrokeOptions<'ramp> {
    /// Full stroke width in path units before the antialiasing fringe.
    pub width: f32,
    /// Color source sampled along the path.
    pub paint: StrokePaint<'ramp>,
    /// Shape to use at open endpoints and dash breaks.
    pub line_cap: StrokeLineCap,
    /// Shape to use where consecutive segments meet.
    pub line_join: StrokeLineJoin,
    /// Largest allowed miter reach expressed as a multiple of the half-width.
    pub miter_limit: f32,
    /// Optional dash pattern. `None` draws a continuous stroke.
    pub dash: Option<StrokeDash>,
}

impl Default for StrokeOptions<'_> {
    fn default() -> Self {
        Self {
            width: 1.0,
            paint: StrokePaint::Solid(Color::WHITE),
            line_cap: StrokeLineCap::Butt,
            line_join: StrokeLineJoin::Miter,
            miter_limit: StrokeLineJoin::MITER_LIMIT,
            dash: None,
        }
    }
}

/// A reusable triangle batch in local coordinates. Append one or more paths, then upload its
/// buffers and emit one draw within a common clip and transform. Crossings composite in path order.
#[derive(Debug, Default)]
pub struct StrokeMesh {
    /// Packed vertices for the accumulated strokes in caller-local coordinates.
    pub vertices: Vec<StrokeVertex>,
    /// Triangle-list indices into [`Self::vertices`].
    pub indices: Vec<u32>,
    /// Conservative bounds of the current mesh including its antialiasing fringe.
    pub bounds: Option<Rect>,
    raw_bounds: Option<Bounds>,
    batch_start: usize,
    batch_bounds: Option<Bounds>,
    dash_truncated: bool,
    scratch: Scratch,
}

/// One layer's index range and local bounds within a shared [`StrokeMesh`].
#[derive(Debug, Clone, PartialEq)]
pub struct StrokeBatch {
    /// Index interval within the containing mesh's index stream.
    pub indices: Range<u32>,
    /// Conservative local bounds of the vertices used by this interval.
    pub bounds: Rect,
}

impl StrokeBatch {
    /// The GPU offset is relative to the beginning of the entire mesh's uploaded index stream.
    pub fn emit_vertex_pulled_material(
        &self,
        out: &mut DrawList,
        material: MaterialId,
        index_stream_offset: u32,
        opacity: f32,
    ) -> bool {
        let Some(count) = self.indices.end.checked_sub(self.indices.start) else {
            return false;
        };
        let Some(base_index) = index_stream_offset.checked_add(self.indices.start) else {
            return false;
        };
        if count == 0
            || !count.is_multiple_of(3)
            || base_index.checked_add(count - 1).is_none()
            || !opacity.is_finite()
            || opacity <= 0.0
        {
            return false;
        }
        out.push_material(
            self.bounds,
            material,
            &base_index.to_le_bytes(),
            opacity.min(1.0),
            count,
        );
        true
    }
}

#[derive(Debug, Default)]
struct Scratch {
    edges: Vec<FlattenedEdge>,
    points: Vec<Center>,
    runs: Vec<Range<usize>>,
}

impl StrokeMesh {
    /// Creates an empty mesh and reusable tessellation scratch storage.
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears the batch and keeps all output and tessellation storage for the next frame.
    pub fn clear(&mut self) {
        self.vertices.clear();
        self.indices.clear();
        self.bounds = None;
        self.raw_bounds = None;
        self.batch_start = 0;
        self.batch_bounds = None;
        self.dash_truncated = false;
        self.scratch.edges.clear();
        self.scratch.points.clear();
        self.scratch.runs.clear();
    }

    /// Whether an append since the last [`Self::clear`] reached the dash subdivision limit.
    /// On exhaustion, the mesh keeps the dashed prefix in path order.
    pub fn dash_truncated(&self) -> bool {
        self.dash_truncated
    }

    /// Returns whether any triangles were appended. `scale_factor` is physical pixels per path
    /// unit. Width, tolerance and cull bounds use the path's units. Culling is conservative and
    /// leaves clipping to the caller. An invalid cull rectangle disables culling. See
    /// [`Self::dash_truncated`] for paths that exceed the dash subdivision limit.
    pub fn append_path(
        &mut self,
        path: &VectorPath,
        options: StrokeOptions<'_>,
        scale_factor: f32,
        tolerance: f32,
        cull_rect: Option<Rect>,
    ) -> bool {
        let Some(style) = Style::new(options, scale_factor, tolerance) else {
            return false;
        };
        let Some(bounds) = path.control_bounds() else {
            return false;
        };
        let viewport = cull_rect
            .and_then(Bounds::from_rect)
            .map(|cull| cull.expanded(style.outset()));
        if viewport.is_some_and(|viewport| !bounds.overlaps(viewport)) {
            return false;
        }

        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.edges.clear();
        path.flatten(tolerance, |edge| {
            if edge.points[0] != edge.points[1] {
                scratch.edges.push(edge);
            }
        });
        let emitted = self.append_edges(path, style, viewport, &mut scratch);
        self.scratch = scratch;
        emitted
    }

    fn append_edges(
        &mut self,
        path: &VectorPath,
        mut style: Style<'_>,
        viewport: Option<Bounds>,
        scratch: &mut Scratch,
    ) -> bool {
        let Some(last) = scratch.edges.last() else {
            return false;
        };
        style.length = last.arc_length[1];
        let first_vertex = self.vertices.len();
        let first_index = self.indices.len();
        let mut strip = Strip::new(&mut self.vertices, &mut self.indices, style);
        let mut dash = DashCursor::new(style.options.dash);
        let mut truncated = false;
        for edges in scratch
            .edges
            .chunk_by(|left, right| left.subpath_index == right.subpath_index)
        {
            scratch.points.clear();
            scratch.runs.clear();
            let mut open = None;
            for edge in edges {
                if let Some(dash) = &mut dash {
                    let points @ [start, end] = edge.points.map(wide);
                    let length = distance(start, end);
                    let window = match viewport {
                        Some(viewport) => viewport.clip_line(points),
                        None => Some([0.0, 1.0]),
                    };
                    let Some([enter, exit]) = window.filter(|[enter, exit]| enter < exit) else {
                        finish_run(&scratch.points, &mut scratch.runs, &mut open);
                        dash.advance(length);
                        continue;
                    };
                    let [first, last] = [enter * length, exit * length];
                    if first > 0.0 {
                        finish_run(&scratch.points, &mut scratch.runs, &mut open);
                        dash.advance(first);
                    }
                    let walked = dash.walk(last - first, |interval, finished| {
                        let [from, to] = interval.map(|at| center_at(edge, (first + at) / length));
                        push_span(&mut scratch.points, &mut open, from, to);
                        if finished {
                            finish_run(&scratch.points, &mut scratch.runs, &mut open);
                        }
                    });
                    if walked.is_break() {
                        truncated = true;
                        break;
                    }
                    if last < length {
                        finish_run(&scratch.points, &mut scratch.runs, &mut open);
                        dash.advance(length - last);
                    }
                } else {
                    push_span(
                        &mut scratch.points,
                        &mut open,
                        center_at(edge, 0.0),
                        center_at(edge, 1.0),
                    );
                }
            }
            finish_run(&scratch.points, &mut scratch.runs, &mut open);
            if scratch.runs.is_empty() {
                if truncated {
                    break;
                }
                continue;
            }
            let closed = path.subpath_is_closed(edges[0].subpath_index) == Some(true)
                && scratch.points[0].arc == edges[0].arc_length[0]
                && scratch.points.last().is_some_and(|point| {
                    point.arc == edges.last().expect("a contour is nonempty").arc_length[1]
                });
            let seam = closed.then(|| {
                let last = scratch.points.len() - 1;
                strip.join(
                    scratch.points[last - 1],
                    scratch.points[last],
                    scratch.points[0],
                    scratch.points[1],
                )
            });
            for (index, run) in scratch.runs.iter().enumerate() {
                let start = seam.filter(|_| index == 0).map(|(_, start)| start);
                let end = seam
                    .filter(|_| index + 1 == scratch.runs.len())
                    .map(|(end, _)| end);
                strip.run(&scratch.points[run.clone()], start, end);
            }
            if truncated {
                break;
            }
        }
        self.dash_truncated |= truncated;
        let added = strip.bounds;
        let mut bounds = self.raw_bounds;
        if let Some(added) = added {
            added.include_in(&mut bounds);
        }
        let overflowed = strip.overflowed;
        if !overflowed
            && self.indices.len() > first_index
            && let Some((added, raw_bounds)) = added.zip(bounds)
            && let Some(rect) = raw_bounds.rect()
        {
            self.raw_bounds = Some(raw_bounds);
            self.bounds = Some(rect);
            added.include_in(&mut self.batch_bounds);
            true
        } else {
            self.vertices.truncate(first_vertex);
            self.indices.truncate(first_index);
            false
        }
    }

    /// Appends 24 bytes per vertex to caller-owned upload storage.
    pub fn append_vertex_bytes(&self, out: &mut Vec<u8>) {
        out.reserve(self.vertices.len() * StrokeVertex::BYTE_SIZE);
        for vertex in &self.vertices {
            out.extend_from_slice(&vertex.to_bytes());
        }
    }

    /// Appends little-endian `u32` indices to caller-owned upload storage.
    pub fn append_index_bytes(&self, out: &mut Vec<u8>) {
        out.reserve(self.indices.len() * size_of::<u32>());
        for index in &self.indices {
            out.extend_from_slice(&index.to_le_bytes());
        }
    }

    /// Marks the end of a layer without clearing or rebasing the mesh. The next call starts
    /// from this boundary, so layers with different clips can share the same upload buffer.
    pub fn finish_batch(&mut self) -> Option<StrokeBatch> {
        let bounds = self.batch_bounds?.rect()?;
        let end = u32::try_from(self.indices.len()).ok()?;
        let start = u32::try_from(self.batch_start).ok()?;
        if start >= end {
            return None;
        }
        self.batch_bounds = None;
        self.batch_start = self.indices.len();
        Some(StrokeBatch {
            indices: start..end,
            bounds,
        })
    }

    /// Emits one vertex-pulled triangle-list draw. The payload is the little-endian `u32`
    /// offset of this mesh's first index in the caller's GPU storage. With a shader that reads
    /// `indices[base_index + vertex_index]`, append all wires in the same layer before emitting.
    pub fn emit_vertex_pulled_material(
        &self,
        out: &mut DrawList,
        material: MaterialId,
        base_index: u32,
        opacity: f32,
    ) -> bool {
        let (Some(bounds), Ok(count)) = (self.bounds, u32::try_from(self.indices.len())) else {
            return false;
        };
        StrokeBatch {
            indices: 0..count,
            bounds,
        }
        .emit_vertex_pulled_material(out, material, base_index, opacity)
    }
}

#[derive(Debug, Clone, Copy)]
struct Center {
    point: Wide,
    arc: f64,
}

fn center_at(edge: &FlattenedEdge, fraction: f64) -> Center {
    let [start, end] = edge.points.map(wide);
    let [start_arc, end_arc] = edge.arc_length;
    Center {
        point: lerp(start, end, fraction),
        arc: start_arc * (1.0 - fraction) + end_arc * fraction,
    }
}

fn push_span(points: &mut Vec<Center>, open: &mut Option<usize>, from: Center, to: Center) {
    if from.point == to.point {
        return;
    }
    if open.is_none() {
        *open = Some(points.len());
        points.push(from);
    }
    if points.last().is_some_and(|last| last.point != to.point) {
        points.push(to);
    }
}

fn finish_run(points: &[Center], runs: &mut Vec<Range<usize>>, open: &mut Option<usize>) {
    if let Some(start) = open.take() {
        runs.push(start..points.len());
    }
}

struct DashCursor {
    dash: f64,
    period: f64,
    position: f64,
    transitions: u32,
}

impl DashCursor {
    fn new(pattern: Option<StrokeDash>) -> Option<Self> {
        let pattern = pattern.filter(|pattern| pattern.gap_len > 0.0)?;
        let dash = f64::from(pattern.dash_len);
        let period = dash + f64::from(pattern.gap_len);
        (period > dash).then_some(Self {
            dash,
            period,
            position: f64::from(pattern.phase).rem_euclid(period),
            transitions: 0,
        })
    }

    fn advance(&mut self, length: f64) {
        let position = (self.position + length.rem_euclid(self.period)).rem_euclid(self.period);
        self.position = if position < self.period {
            position
        } else {
            0.0
        };
    }

    fn walk(&mut self, length: f64, mut emit: impl FnMut([f64; 2], bool)) -> ControlFlow<()> {
        const MAX_TRANSITIONS: u32 = 8192;
        let mut cursor = 0.0;
        while cursor < length {
            if self.transitions == MAX_TRANSITIONS {
                return ControlFlow::Break(());
            }
            let on = self.position < self.dash;
            let boundary = if on { self.dash } else { self.period };
            let remaining = boundary - self.position;
            let available = length - cursor;
            let next = (cursor + remaining).min(length);
            let finished = remaining <= available;
            if next <= cursor {
                if remaining == 0.0 {
                    self.position = 0.0;
                    continue;
                }
                return ControlFlow::Break(());
            }
            if on {
                emit([cursor, next], finished);
            }
            cursor = next;
            if finished {
                self.transitions += 1;
                self.position = if on { self.dash } else { 0.0 };
            } else {
                self.position = (self.position + available).min(boundary.next_down());
            }
        }
        ControlFlow::Continue(())
    }
}

#[derive(Clone, Copy)]
struct Style<'ramp> {
    options: StrokeOptions<'ramp>,
    inner: f64,
    outer: f64,
    feather: f64,
    attenuation: f32,
    tolerance: f64,
    length: f64,
}

impl<'ramp> Style<'ramp> {
    fn new(options: StrokeOptions<'ramp>, scale_factor: f32, tolerance: f32) -> Option<Self> {
        let valid_color = |color: Color| color.to_array().into_iter().all(f32::is_finite);
        let paint_visible = match options.paint {
            StrokePaint::Solid(color) => valid_color(color) && color.a > 0.0,
            StrokePaint::Gradient { start, end } => {
                valid_color(start) && valid_color(end) && start.a.max(end.a) > 0.0
            }
            StrokePaint::Ramp(ramp) => ramp.stops().iter().any(|stop| stop.color.a > 0.0),
        };
        let invalid_dash = options.dash.is_some_and(|dash| {
            ![dash.dash_len, dash.gap_len, dash.phase]
                .into_iter()
                .all(f32::is_finite)
                || dash.dash_len <= 0.0
                || dash.gap_len < 0.0
        });
        if !paint_visible
            || !options.width.is_finite()
            || options.width <= 0.0
            || !options.miter_limit.is_finite()
            || !scale_factor.is_finite()
            || scale_factor <= 0.0
            || invalid_dash
        {
            return None;
        }
        let width = f64::from(options.width);
        let feather = 1.0 / f64::from(scale_factor);
        Some(Self {
            options,
            inner: (width - feather).max(0.0) * 0.5,
            outer: (width.max(feather) + feather) * 0.5,
            feather,
            attenuation: (width / feather).min(1.0) as f32,
            tolerance: tolerance_or_default(tolerance),
            length: 0.0,
        })
    }

    fn outset(self) -> f64 {
        let miter = if self.options.line_join == StrokeLineJoin::Miter {
            f64::from(self.options.miter_limit).max(1.0)
        } else {
            1.0
        };
        let cap = if self.options.line_cap == StrokeLineCap::Square {
            std::f64::consts::SQRT_2
        } else {
            1.0
        };
        self.outer * miter.max(cap) + self.feather * 0.5
    }

    fn fraction(self, arc: f64) -> f32 {
        (arc / self.length).clamp(0.0, 1.0) as f32
    }

    fn color(self, fraction: f32) -> [f32; 4] {
        let premultiply = |color: Color| {
            let alpha = color.a.clamp(0.0, 1.0) * self.attenuation;
            if alpha == 0.0 {
                [0.0; 4]
            } else {
                [color.r * alpha, color.g * alpha, color.b * alpha, alpha]
            }
        };
        match self.options.paint {
            StrokePaint::Solid(color) => premultiply(color),
            StrokePaint::Gradient { start, end } => {
                let weights = [1.0 - f64::from(fraction), f64::from(fraction)];
                let [start, end] = [premultiply(start), premultiply(end)];
                std::array::from_fn(|channel| {
                    (f64::from(start[channel]) * weights[0] + f64::from(end[channel]) * weights[1])
                        as f32
                })
            }
            StrokePaint::Ramp(ramp) => premultiply(ramp.sample(fraction)),
        }
    }
}
