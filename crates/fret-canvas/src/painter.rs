//! Vector recording in surface-local logical pixels, with positive Y down.

use std::{
    fmt::Write as _,
    ops::ControlFlow,
    sync::{Mutex, PoisonError},
};

use fret_render::{
    BorderWidths, ClipPolygon, Color, Corners, DrawCmd, DrawList, Icon, IconPath, IconStyle,
    MaterialId, QuadPaint, Rect,
};

use super::{
    VectorPath,
    geometry::{Bounds, Point, lerp, narrow, tolerance_or_default},
    path::{arc_steps, flatten_arc_into, flatten_cubic_into, visit_cubic},
};

mod geometry;
mod stroke;
use geometry::{
    Segment, bounds, circle_point, dashed, grid_axis, point_bounds, polygon_outline,
    polygon_triangles, turn, valid_rect,
};
use stroke::StrokeUnion;

/// Stroke width and tint for vector paint commands.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stroke {
    /// Width of the stroke in logical pixels.
    pub width: f32,
    /// Linear RGBA tint.
    pub color: Color,
}

impl Stroke {
    fn visible(self) -> bool {
        self.width.is_finite() && self.width > 0.0 && visible(self.color)
    }
}

/// A recorded paint operation in surface-local logical pixels.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum CanvasCmd {
    /// Connected straight segments with bevel joins.
    Polyline {
        /// Vertices in traversal order.
        points: Vec<Point>,
        /// Full width of the centered stroke.
        stroke_width: f32,
        /// Straight linear RGBA tint.
        color: Color,
        /// Connects the last vertex back to the first.
        closed: bool,
    },
    /// A single cubic Bézier stroke.
    CubicBezier {
        /// Start of the curve.
        p0: Point,
        /// Interior control point nearest the start.
        p1: Point,
        /// Interior control point nearest the end.
        p2: Point,
        /// End of the curve.
        p3: Point,
        /// Full width of the centered stroke.
        stroke_width: f32,
        /// Straight linear RGBA tint.
        color: Color,
    },
    /// A shared path stroked with the stock painter's bevel joins and butt caps.
    Path {
        /// Centerline, possibly containing multiple subpaths.
        path: VectorPath,
        /// Full width of the centered stroke.
        stroke_width: f32,
        /// Straight linear RGBA tint.
        color: Color,
    },
    /// A simple polygon in either winding, optionally with a centered outline.
    Polygon {
        /// Boundary vertices. The painter closes the final edge.
        points: Vec<Point>,
        /// Straight linear RGBA used inside the boundary.
        fill_color: Color,
        /// Optional outline drawn over the fill.
        stroke: Option<Stroke>,
    },
    /// An axis-aligned grid restricted to a rectangle.
    Grid {
        /// Extent of the grid in surface coordinates.
        rect: Rect,
        /// Distance between vertical lines.
        spacing_x: f32,
        /// Distance between horizontal lines.
        spacing_y: f32,
        /// Reference intersection from which all steps are counted.
        origin: Point,
        /// A major line every N steps, anchored at `origin`. Zero disables major lines.
        major_every: u32,
        /// Tint for ordinary grid lines.
        minor_color: Color,
        /// Tint for every major line.
        major_color: Color,
        /// Width shared by major and minor lines.
        line_width: f32,
    },
    /// An open polyline with a repeating dash pattern.
    DashedStroke {
        /// Vertices in the order along which the dash phase advances.
        points: Vec<Point>,
        /// Length of the on portion of each repeat.
        dash_len: f32,
        /// Length of the off portion of each repeat.
        gap_len: f32,
        /// Distance already traversed in the pattern at the first point.
        phase: f32,
        /// Full width of each dash.
        stroke_width: f32,
        /// Straight linear RGBA tint.
        color: Color,
    },
    /// A circular centerline with a starting angle and signed sweep.
    Arc {
        /// Center of the circle containing the arc.
        center: Point,
        /// Distance from the center to the line of the stroke.
        radius: f32,
        /// Starting angle in radians from the positive X axis.
        start_angle: f32,
        /// Radians, clockwise when positive. Sweep is clamped to one revolution.
        sweep_angle: f32,
        /// Full width of the centered arc stroke.
        stroke_width: f32,
        /// Straight linear RGBA tint.
        color: Color,
    },
    /// A filled circle with an optional centered outline.
    Circle {
        /// Center of the circle.
        center: Point,
        /// Radius of the filled region, before stroking.
        radius: f32,
        /// Straight linear RGBA fill.
        fill_color: Color,
        /// Optional outline centered on the circle edge.
        stroke: Option<Stroke>,
    },
}

/// A tessellated triangle in clockwise surface-space order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasTriangle {
    /// Vertex positions in logical pixels.
    pub points: [Point; 3],
    /// Straight linear RGBA shared by all three vertices.
    pub color: Color,
}

impl CanvasTriangle {
    /// Ten little-endian `f32`s. Six surface-local XY coordinates followed by straight linear RGBA.
    pub fn material_payload(self) -> [u8; 40] {
        let mut bytes = [0; 40];
        for (dest, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(
            self.points
                .into_iter()
                .flatten()
                .chain(self.color.to_array()),
        ) {
            *dest = value.to_le_bytes();
        }
        bytes
    }
}

/// A reusable command recorder. Commands and their output are in paint order.
#[derive(Debug, Default)]
pub struct Painter2D {
    commands: Vec<CanvasCmd>,
    stroke: Mutex<StrokeScratch>,
}

#[derive(Debug, Default)]
struct StrokeScratch {
    points: Vec<Point>,
    polyline: PolylineScratch,
}

#[derive(Debug, Default)]
struct PolylineScratch {
    run: Vec<Point>,
    union: StrokeUnion,
}

enum Shape<'points> {
    Line(Segment),
    Polygon(&'points [Point], Color),
    JoinedStroke(&'points [[Point; 3]], Color),
    Circle(Point, f32, Color, Option<Stroke>),
}

impl Painter2D {
    /// Creates an empty command recorder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends a command at the end of the current paint order.
    pub fn push(&mut self, command: CanvasCmd) {
        self.commands.push(command);
    }

    /// Recorded commands in paint order.
    pub fn commands(&self) -> &[CanvasCmd] {
        &self.commands
    }

    /// Removes all commands and retains storage for typical strokes. Unusually large
    /// stroke-union scratch buffers are trimmed.
    pub fn clear(&mut self) {
        self.commands.clear();
        self.stroke
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .polyline
            .union
            .trim_idle();
    }

    /// Appends nondegenerate clockwise triangles to caller-owned storage.
    /// Polylines have bevel joins and butt caps. Tolerance is measured in logical pixels.
    pub fn tessellate(&self, tolerance: f32, out: &mut Vec<CanvasTriangle>) {
        self.visit_triangles(tolerance, |triangle, _| out.push(triangle));
    }

    /// Emits one three-vertex `CustomMaterial` draw per triangle. The caller's vertex-pulling
    /// pipeline reads `CanvasTriangle::material_payload` and applies the Fret frame and clip ABI.
    pub fn emit_material(&self, out: &mut DrawList, material: MaterialId, tolerance: f32) {
        self.visit_triangles(tolerance, |triangle, bounds| {
            out.push_material(bounds, material, &triangle.material_payload(), 1.0, 3);
        });
    }

    /// Emits independent butt-capped segments from caller-owned points without recording commands.
    pub fn emit_segments(
        out: &mut DrawList,
        segments: impl IntoIterator<Item = [Point; 2]>,
        stroke: Stroke,
    ) {
        if !stroke.visible() {
            return;
        }
        for [start, end] in segments {
            if let Some(segment) = Segment::new(start, end, stroke) {
                segment.emit(out);
            }
        }
    }

    /// Emits stock SDF quads, polygon clips, and single-coverage path masks. Wrap the call in a
    /// pane clip if the strokes must stay within the viewport.
    pub fn emit_draw_list(&self, out: &mut DrawList, tolerance: f32) {
        self.walk(tolerance, |shape| match shape {
            Shape::Line(segment) => segment.emit(out),
            Shape::Polygon(points, color) => {
                if let Some(clip) = ClipPolygon::new(points) {
                    clipped_fill(out, clip, color);
                } else {
                    let outline = polygon_outline(points);
                    if let Some(clip) = ClipPolygon::new(&outline) {
                        clipped_fill(out, clip, color);
                    } else if outline.len() >= 3 {
                        path_mask(out, std::iter::once(outline.as_slice()), color);
                    }
                }
            }
            Shape::JoinedStroke(triangles, color) => {
                path_mask(
                    out,
                    triangles.iter().map(|triangle| triangle.as_slice()),
                    color,
                );
            }
            Shape::Circle(center, radius, color, stroke) => {
                let outer = radius + stroke.map_or(0.0, |stroke| stroke.width * 0.5);
                let Some(bounds) = circle_bounds(center, outer) else {
                    return;
                };
                let width = stroke.map_or(0.0, |stroke| stroke.width.min(outer));
                out.push_quad(
                    bounds,
                    color,
                    BorderWidths::all(width),
                    1.0,
                    QuadPaint {
                        border_color: stroke.map_or(Color::TRANSPARENT, |stroke| stroke.color),
                        corners: Corners::all(outer),
                        decoration: None,
                    },
                );
            }
        });
    }

    fn visit_triangles(&self, tolerance: f32, mut visit: impl FnMut(CanvasTriangle, Rect)) {
        self.walk(tolerance, |shape| {
            let mut emit = |mut points: [Point; 3], color| {
                let winding = turn(points[0], points[1], points[2]);
                if winding == 0.0 {
                    return;
                }
                if winding < 0.0 {
                    points.swap(1, 2);
                }
                if let Some(bounds) = bounds(&points) {
                    visit(CanvasTriangle { points, color }, bounds);
                }
            };
            match shape {
                Shape::Line(segment) => {
                    let [first, second, third, fourth] = segment.corners;
                    emit([first, second, third], segment.color);
                    emit([first, third, fourth], segment.color);
                }
                Shape::Polygon(points, color) => {
                    for triangle in polygon_triangles(points) {
                        emit(triangle, color);
                    }
                }
                Shape::JoinedStroke(triangles, color) => {
                    for &triangle in triangles {
                        emit(triangle, color);
                    }
                }
                Shape::Circle(center, radius, fill, stroke) => {
                    let outer = radius + stroke.map_or(0.0, |stroke| stroke.width * 0.5);
                    if circle_bounds(center, outer).is_none() {
                        return;
                    }
                    let count = arc_steps(
                        f64::from(outer),
                        std::f64::consts::TAU,
                        tolerance_or_default(tolerance),
                    )
                    .max(3);
                    let inner = stroke.map_or(outer, |stroke| (outer - stroke.width).max(0.0));
                    for index in 0..count {
                        let pair = [index, (index + 1) % count]
                            .map(|index| std::f64::consts::TAU * index as f64 / count as f64);
                        let [outer_a, outer_b] =
                            pair.map(|angle| circle_point(center, outer, angle));
                        if visible(fill) {
                            emit([center, outer_a, outer_b], fill);
                        }
                        if let Some(stroke) = stroke {
                            let [inner_a, inner_b] =
                                pair.map(|angle| circle_point(center, inner, angle));
                            emit([inner_a, outer_a, outer_b], stroke.color);
                            emit([inner_a, outer_b, inner_b], stroke.color);
                        }
                    }
                }
            }
        });
    }

    fn walk(&self, tolerance: f32, mut visit: impl FnMut(Shape<'_>)) {
        let mut scratch = self.stroke.lock().unwrap_or_else(PoisonError::into_inner);
        let StrokeScratch {
            points: flattened,
            polyline: scratch,
        } = &mut *scratch;
        for command in self.commands() {
            let mut line = |start, end, stroke| {
                if let Some(segment) = Segment::new(start, end, stroke) {
                    visit(Shape::Line(segment));
                }
            };
            match command {
                CanvasCmd::Polyline {
                    points,
                    stroke_width,
                    color,
                    closed,
                } => {
                    polyline(
                        points,
                        Stroke {
                            width: *stroke_width,
                            color: *color,
                        },
                        *closed,
                        scratch,
                        &mut visit,
                    );
                }
                CanvasCmd::CubicBezier {
                    p0,
                    p1,
                    p2,
                    p3,
                    stroke_width,
                    color,
                } => {
                    let stroke = Stroke {
                        width: *stroke_width,
                        color: *color,
                    };
                    if stroke.visible() {
                        flatten_cubic_into([*p0, *p1, *p2, *p3], tolerance, flattened);
                        polyline(flattened, stroke, false, scratch, &mut visit);
                    }
                }
                CanvasCmd::Path {
                    path,
                    stroke_width,
                    color,
                } => {
                    let stroke = Stroke {
                        width: *stroke_width,
                        color: *color,
                    };
                    if stroke.visible() {
                        stroke_path(path, tolerance, stroke, flattened, scratch, &mut visit);
                    }
                }
                CanvasCmd::Polygon {
                    points,
                    fill_color,
                    stroke,
                } => {
                    if visible(*fill_color) {
                        visit(Shape::Polygon(points, *fill_color));
                    }
                    if let Some(stroke) = stroke {
                        polyline(points, *stroke, true, scratch, &mut visit);
                    }
                }
                CanvasCmd::Grid {
                    rect,
                    spacing_x,
                    spacing_y,
                    origin,
                    major_every,
                    minor_color,
                    major_color,
                    line_width,
                } => {
                    if !valid_rect(*rect) {
                        continue;
                    }
                    let right = rect.x + rect.width;
                    let bottom = rect.y + rect.height;
                    for (axis, (min, max, spacing)) in
                        [(rect.x, right, *spacing_x), (rect.y, bottom, *spacing_y)]
                            .into_iter()
                            .enumerate()
                    {
                        grid_axis(
                            min,
                            max,
                            origin[axis],
                            spacing,
                            *major_every,
                            |tick, major| {
                                let color = if major { *major_color } else { *minor_color };
                                let (start, end) = if axis == 0 {
                                    ([tick, rect.y], [tick, bottom])
                                } else {
                                    ([rect.x, tick], [right, tick])
                                };
                                line(
                                    start,
                                    end,
                                    Stroke {
                                        width: *line_width,
                                        color,
                                    },
                                );
                            },
                        );
                    }
                }
                CanvasCmd::DashedStroke {
                    points,
                    dash_len,
                    gap_len,
                    phase,
                    stroke_width,
                    color,
                } => {
                    let stroke = Stroke {
                        width: *stroke_width,
                        color: *color,
                    };
                    if stroke.visible() {
                        dashed(points, *dash_len, *gap_len, *phase, |start, end| {
                            line(start, end, stroke)
                        });
                    }
                }
                CanvasCmd::Arc {
                    center,
                    radius,
                    start_angle,
                    sweep_angle,
                    stroke_width,
                    color,
                } => {
                    let stroke = Stroke {
                        width: *stroke_width,
                        color: *color,
                    };
                    if stroke.visible() {
                        flatten_arc_into(
                            *center,
                            *radius,
                            *start_angle,
                            *sweep_angle,
                            tolerance,
                            flattened,
                        );
                        let closed = flattened.len() > 2 && flattened.first() == flattened.last();
                        polyline(flattened, stroke, closed, scratch, &mut visit);
                    }
                }
                CanvasCmd::Circle {
                    center,
                    radius,
                    fill_color,
                    stroke,
                } => {
                    let stroke = stroke.filter(|stroke| stroke.visible());
                    if radius.is_finite()
                        && *radius > 0.0
                        && (visible(*fill_color) || stroke.is_some())
                    {
                        let fill = if visible(*fill_color) {
                            *fill_color
                        } else {
                            Color::TRANSPARENT
                        };
                        visit(Shape::Circle(*center, *radius, fill, stroke));
                    }
                }
            }
        }
    }
}

/// Visits the visible chords of a cubic in order. The visitor can stop at any chord.
/// Coordinates and tolerance use the same units as `clip`.
pub fn visit_clipped_cubic<B>(
    cubic: [Point; 4],
    tolerance: f32,
    clip: Rect,
    mut visit: impl FnMut([Point; 2]) -> ControlFlow<B>,
) -> ControlFlow<B> {
    let Some(clip) = Bounds::from_rect(clip) else {
        return ControlFlow::Continue(());
    };
    visit_cubic(cubic, tolerance, |edge| match clip.clip_line(edge) {
        Some(range) => visit(range.map(|t| narrow(lerp(edge[0], edge[1], t)))),
        None => ControlFlow::Continue(()),
    })
}

fn stroke_path(
    path: &VectorPath,
    tolerance: f32,
    stroke: Stroke,
    points: &mut Vec<Point>,
    scratch: &mut PolylineScratch,
    visit: &mut impl FnMut(Shape<'_>),
) {
    points.clear();
    let mut previous = 0;
    path.flatten(tolerance, |edge| {
        if edge.subpath_index != previous {
            polyline(
                points,
                stroke,
                path.subpath_is_closed(previous).unwrap_or(false),
                scratch,
                visit,
            );
            points.clear();
            previous = edge.subpath_index;
        }
        if points.is_empty() {
            points.push(edge.points[0]);
        }
        points.push(edge.points[1]);
    });
    polyline(
        points,
        stroke,
        path.subpath_is_closed(previous).unwrap_or(false),
        scratch,
        visit,
    );
}

fn visible(color: Color) -> bool {
    color.a > 0.0 && color.to_array().into_iter().all(f32::is_finite)
}

fn polyline(
    points: &[Point],
    stroke: Stroke,
    closed: bool,
    scratch: &mut PolylineScratch,
    visit: &mut impl FnMut(Shape<'_>),
) {
    if !stroke.visible() {
        return;
    }
    for run in points.split(|point| !point.iter().all(|coord| coord.is_finite())) {
        let path = &mut scratch.run;
        path.clear();
        path.extend_from_slice(run);
        path.dedup();
        let closed = closed && run.len() == points.len();
        if closed && path.len() > 2 && path.first() == path.last() {
            path.pop();
        }
        match path.as_slice() {
            [start, end] => {
                if let Some(segment) = Segment::new(*start, *end, stroke) {
                    visit(Shape::Line(segment));
                }
            }
            [_, _, _, ..] => {
                visit(Shape::JoinedStroke(
                    scratch.union.joined_triangles(path, stroke, closed),
                    stroke.color,
                ));
            }
            _ => (),
        }
    }
}

/// A single nonzero fill accumulates geometric coverage before applying the tint. Shared mesh
/// edges cancel within the compound path, including where multiple triangles meet one edge.
fn path_mask<'points>(
    out: &mut DrawList,
    contours: impl Iterator<Item = &'points [Point]> + Clone,
    color: Color,
) {
    let Some(bounds) = point_bounds(contours.clone().flatten().copied()) else {
        return;
    };
    let mut data = String::new();
    for contour in contours {
        if let Some(([x, y], rest)) = contour.split_first() {
            let _ = write!(data, "M {x} {y} ");
            for [x, y] in rest {
                let _ = write!(data, "L {x} {y} ");
            }
            data.push_str("Z ");
        }
    }
    let icon = Icon::new([IconPath::new(data, IconStyle::Fill)]).with_view_box(bounds);
    out.push_icon(&icon, bounds, color);
}

fn clipped_fill(out: &mut DrawList, clip: ClipPolygon, color: Color) {
    let bounds = clip.bounds();
    out.push_clip_polygon(clip);
    solid_quad(out, bounds, color);
    out.push(DrawCmd::PopClip);
}

fn solid_quad(out: &mut DrawList, bounds: Rect, color: Color) {
    out.push_quad(
        bounds,
        color,
        BorderWidths::default(),
        1.0,
        QuadPaint::default(),
    );
}

fn circle_bounds(center: Point, radius: f32) -> Option<Rect> {
    let [x, y] = center;
    bounds(&[[x - radius, y - radius], [x + radius, y + radius]])
}
