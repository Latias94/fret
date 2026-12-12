//! Reusable paths and their shared parameterized centerline approximation.

use std::ops::{ControlFlow, Deref, DerefMut};

use fret_render::Rect;

use super::geometry::{Bounds, Point, Wide, distance, finite, narrow, tolerance_or_default, wide};

mod curves;
mod hit;
pub(super) use curves::arc_steps;
use curves::{Bezier, CircleArc};
pub use hit::{
    PathHit, PathSample, hit_test_cubic, hit_test_path, hit_test_polyline,
    sample_cubic_at_arc_fraction, sample_cubic_at_t,
};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Curve {
    Line([Point; 2]),
    Bezier(Bezier),
    Arc(CircleArc),
}

#[derive(Debug, Clone, Copy)]
enum Span {
    Line,
    Bezier(Bezier),
    Arc(CircleArc),
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Contour(u32);

impl Contour {
    const CLOSED: u32 = 1 << 31;

    fn new(first_segment: usize) -> Option<Self> {
        let start = u32::try_from(first_segment).ok()?;
        (start < Self::CLOSED).then_some(Self(start))
    }

    fn first_segment(self) -> usize {
        (self.0 & !Self::CLOSED) as usize
    }

    fn closed(self) -> bool {
        self.0 & Self::CLOSED != 0
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
enum Verb {
    #[default]
    Line,
    Quad,
    Cubic,
    Arc,
}

#[derive(Debug, Clone)]
enum InlineBuffer<Item, const INLINE: usize> {
    Inline { items: [Item; INLINE], len: u8 },
    Heap(Vec<Item>),
}

impl<Item: Copy + Default, const INLINE: usize> Default for InlineBuffer<Item, INLINE> {
    fn default() -> Self {
        const { assert!(INLINE <= u8::MAX as usize) };
        Self::Inline {
            items: [Item::default(); INLINE],
            len: 0,
        }
    }
}

impl<Item: Copy, const INLINE: usize> InlineBuffer<Item, INLINE> {
    fn push(&mut self, item: Item) {
        match self {
            Self::Inline { items, len } if usize::from(*len) < INLINE => {
                items[usize::from(*len)] = item;
                *len += 1;
            }
            Self::Inline { items, .. } => {
                let mut heap = Vec::with_capacity(INLINE * 2);
                heap.extend_from_slice(items);
                heap.push(item);
                *self = Self::Heap(heap);
            }
            Self::Heap(heap) => heap.push(item),
        }
    }

    fn clear(&mut self) {
        match self {
            Self::Inline { len, .. } => *len = 0,
            Self::Heap(heap) => heap.clear(),
        }
    }
}

impl<Item, const INLINE: usize> Deref for InlineBuffer<Item, INLINE> {
    type Target = [Item];

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Inline { items, len } => &items[..usize::from(*len)],
            Self::Heap(items) => items,
        }
    }
}

impl<Item, const INLINE: usize> DerefMut for InlineBuffer<Item, INLINE> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        match self {
            Self::Inline { items, len } => &mut items[..usize::from(*len)],
            Self::Heap(items) => items,
        }
    }
}

impl<Item: PartialEq, const INLINE: usize> PartialEq for InlineBuffer<Item, INLINE> {
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

/// One flattened chord. `t` is local to the original segment, including implicit close segments.
/// Arc lengths are cumulative across the path and do not include moves between subpaths.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlattenedEdge {
    /// Chord start and end in path coordinates.
    pub points: [Point; 2],
    /// Start and end parameters on the source segment.
    pub t: [f32; 2],
    /// Cumulative flattened lengths at the start and end.
    pub arc_length: [f64; 2],
    /// Zero-based index of the contour containing the edge.
    pub subpath_index: usize,
    /// Zero-based index of the original segment in that contour.
    pub segment_index: usize,
}

/// An immutable, multi-subpath centerline with cached conservative bounds.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct VectorPath {
    contours: InlineBuffer<Contour, 8>,
    verbs: InlineBuffer<Verb, 8>,
    points: InlineBuffer<Point, 16>,
    control_bounds: Option<Bounds>,
}

impl VectorPath {
    /// Conservative bounds of the segments, or `None` if empty or unrepresentable.
    pub fn bounds(&self) -> Option<Rect> {
        self.control_bounds?.rect()
    }

    /// Number of subpaths, including any with no recorded segments.
    pub fn subpath_count(&self) -> usize {
        self.contours.len()
    }

    /// Whether the given subpath has an explicit close command.
    pub fn subpath_is_closed(&self, subpath_index: usize) -> Option<bool> {
        self.contours
            .get(subpath_index)
            .map(|contour| contour.closed())
    }

    /// Visits chords in path order without allocating. Tolerance is in the path's coordinate units.
    pub fn flatten(&self, tolerance: f32, mut visit: impl FnMut(FlattenedEdge)) {
        self.visit(tolerance, |edge, _| visit(edge));
    }

    pub(super) fn control_bounds(&self) -> Option<Bounds> {
        self.control_bounds
    }

    fn visit(&self, tolerance: f32, mut visit: impl FnMut(FlattenedEdge, Span)) {
        let mut length = 0.0;
        let mut points = self.points.iter().copied();
        for (subpath_index, contour) in self.contours.iter().enumerate() {
            let end = self
                .contours
                .get(subpath_index + 1)
                .map_or(self.verbs.len(), |next| next.first_segment());
            let verbs = &self.verbs[contour.first_segment()..end];
            let Some(start) = points.next() else {
                return;
            };
            let mut cursor = start;
            let mut emit = |segment: Curve, segment_index| {
                segment.flatten(tolerance, |points, range, span| {
                    let next = length + distance(wide(points[0]), wide(points[1]));
                    visit(
                        FlattenedEdge {
                            points,
                            t: range.map(|parameter| parameter as f32),
                            arc_length: [length, next],
                            subpath_index,
                            segment_index,
                        },
                        span,
                    );
                    length = next;
                });
            };
            for (segment_index, &verb) in verbs.iter().enumerate() {
                let Some(segment) = verb.curve(cursor, &mut points) else {
                    return;
                };
                cursor = segment.end();
                emit(segment, segment_index);
            }
            if contour.closed() && !verbs.is_empty() {
                emit(Curve::Line([cursor, start]), verbs.len());
            }
        }
    }
}

impl Verb {
    fn curve(self, start: Point, points: &mut impl Iterator<Item = Point>) -> Option<Curve> {
        Some(match self {
            Self::Line => Curve::Line([start, points.next()?]),
            Self::Quad => Curve::Bezier(Bezier::quad([start, points.next()?, points.next()?])),
            Self::Cubic => Curve::Bezier(Bezier::cubic([
                start,
                points.next()?,
                points.next()?,
                points.next()?,
            ])?),
            Self::Arc => {
                let center = points.next()?;
                let [radius, angle] = points.next()?;
                let [sweep, _] = points.next()?;
                Curve::Arc(CircleArc::new(center, radius, angle, sweep)?)
            }
        })
    }
}

/// Records subpaths in reusable storage. Non-finite commands are ignored. Start each subpath
/// with `move_to`, or let `arc` start at its first point. `close` ends the current subpath.
#[derive(Debug, Default)]
pub struct PathBuilder {
    path: VectorPath,
    cursor: Option<Point>,
}

impl PathBuilder {
    /// Creates a builder with no active subpath.
    pub fn new() -> Self {
        Self::default()
    }

    /// Drops all recorded segments while retaining their storage.
    pub fn clear(&mut self) -> &mut Self {
        self.path.contours.clear();
        self.path.verbs.clear();
        self.path.points.clear();
        self.path.control_bounds = None;
        self.cursor = None;
        self
    }

    /// Borrows the path recorded so far for immediate queries or drawing.
    pub fn as_path(&self) -> &VectorPath {
        &self.path
    }

    /// Transfers the finished path out of the builder.
    pub fn build(self) -> VectorPath {
        self.path
    }

    /// Starts a new subpath at a finite point.
    pub fn move_to(&mut self, point: Point) -> &mut Self {
        if finite(point)
            && let Some(contour) = Contour::new(self.path.verbs.len())
        {
            self.path.contours.push(contour);
            self.path.points.push(point);
            self.cursor = Some(point);
        }
        self
    }

    /// Appends a straight segment from the current point to `end`.
    pub fn line_to(&mut self, end: Point) -> &mut Self {
        if let Some(start) = self.cursor.filter(|_| finite(end)) {
            self.push(Curve::Line([start, end]), Verb::Line, [end]);
        }
        self
    }

    /// Appends a quadratic Bézier segment to the current subpath.
    pub fn quad_to(&mut self, control: Point, end: Point) -> &mut Self {
        if let Some(start) = self.cursor.filter(|_| finite(control) && finite(end)) {
            self.push(
                Curve::Bezier(Bezier::quad([start, control, end])),
                Verb::Quad,
                [control, end],
            );
        }
        self
    }

    /// Appends a cubic Bézier segment with two interior controls in traversal order.
    pub fn cubic_to(&mut self, first: Point, second: Point, end: Point) -> &mut Self {
        if let Some(cubic) = self
            .cursor
            .and_then(|start| Bezier::cubic([start, first, second, end]))
        {
            self.push(Curve::Bezier(cubic), Verb::Cubic, [first, second, end]);
        }
        self
    }

    /// Connects the current point to the start of a circular arc. Radians run clockwise in
    /// surface space, and sweeps are capped to one revolution.
    pub fn arc(&mut self, center: Point, radius: f32, start: f32, sweep: f32) -> &mut Self {
        if let Some(arc) = CircleArc::new(center, radius, start, sweep) {
            let first = narrow(arc.point(0.0));
            match self.cursor {
                None => {
                    self.move_to(first);
                }
                Some(previous) if previous != first => {
                    self.line_to(first);
                }
                _ => {}
            }
            if self.cursor.is_some() {
                self.push(
                    Curve::Arc(arc),
                    Verb::Arc,
                    [center, [radius, start], [sweep, 0.0]],
                );
            }
        }
        self
    }

    /// Closes the active contour back to its starting point and ends its recording.
    pub fn close(&mut self) -> &mut Self {
        if self.cursor.take().is_some()
            && let Some(contour) = self.path.contours.last_mut()
        {
            contour.0 |= Contour::CLOSED;
        }
        self
    }

    fn push<const COUNT: usize>(&mut self, curve: Curve, verb: Verb, points: [Point; COUNT]) {
        curve.bounds().include_in(&mut self.path.control_bounds);
        self.cursor = Some(curve.end());
        self.path.verbs.push(verb);
        for point in points {
            self.path.points.push(point);
        }
    }
}

impl Curve {
    fn bounds(self) -> Bounds {
        match self {
            Self::Line([start, end]) => Bounds {
                min: [start[0].min(end[0]), start[1].min(end[1])].map(f64::from),
                max: [start[0].max(end[0]), start[1].max(end[1])].map(f64::from),
            },
            Self::Bezier(curve) => curve.bounds(),
            Self::Arc(arc) => arc.bounds(),
        }
    }

    fn end(self) -> Point {
        match self {
            Self::Line([_, end]) => end,
            Self::Bezier(curve) => narrow(curve.0[3]),
            Self::Arc(arc) => narrow(arc.point(1.0)),
        }
    }

    fn flatten(self, tolerance: f32, mut emit: impl FnMut([Point; 2], [f64; 2], Span)) {
        let tolerance = tolerance_or_default(tolerance);
        match self {
            Self::Line(points) => emit(points, [0.0, 1.0], Span::Line),
            Self::Bezier(curve) => curve.flatten(tolerance, |leaf, range| {
                emit(leaf.ends().map(narrow), range, Span::Bezier(leaf));
            }),
            Self::Arc(arc) => arc.flatten(tolerance, |points, range| {
                emit(points.map(narrow), range, Span::Arc(arc));
            }),
        }
    }
}

/// Adaptive De Casteljau approximation with at most 4096 chords.
/// Non-finite controls return an empty path. Invalid tolerance uses 0.25 units.
pub fn flatten_cubic(points: [Point; 4], tolerance: f32) -> Vec<Point> {
    let mut out = Vec::new();
    flatten_cubic_into(points, tolerance, &mut out);
    out
}

pub(super) fn flatten_cubic_into(points: [Point; 4], tolerance: f32, out: &mut Vec<Point>) {
    out.clear();
    if let Some(curve) = Bezier::cubic(points) {
        collect_points(points[0], Curve::Bezier(curve), tolerance, out);
    }
}

/// Circular approximation with bounded chord error and at most 1024 chords.
pub fn flatten_arc(
    center: Point,
    radius: f32,
    start: f32,
    sweep: f32,
    tolerance: f32,
) -> Vec<Point> {
    let mut out = Vec::new();
    flatten_arc_into(center, radius, start, sweep, tolerance, &mut out);
    out
}

pub(super) fn flatten_arc_into(
    center: Point,
    radius: f32,
    start: f32,
    sweep: f32,
    tolerance: f32,
    out: &mut Vec<Point>,
) {
    out.clear();
    if let Some(arc) = CircleArc::new(center, radius, start, sweep) {
        collect_points(narrow(arc.point(0.0)), Curve::Arc(arc), tolerance, out);
    }
}

fn collect_points(start: Point, curve: Curve, tolerance: f32, points: &mut Vec<Point>) {
    points.push(start);
    curve.flatten(tolerance, |[_, end], _, _| {
        if points.last() != Some(&end) {
            points.push(end);
        }
    });
}

pub(super) fn visit_cubic<Break>(
    cubic: [Point; 4],
    tolerance: f32,
    mut visit: impl FnMut([Wide; 2]) -> ControlFlow<Break>,
) -> ControlFlow<Break> {
    let Some(curve) = Bezier::cubic(cubic) else {
        return ControlFlow::Continue(());
    };
    curve.try_flatten(tolerance_or_default(tolerance), |leaf, _| {
        visit(leaf.ends().map(|point| wide(narrow(point))))
    })
}

pub(super) fn cubic_tangent(cubic: [Point; 4], parameter: f64) -> Wide {
    Bezier::cubic(cubic).map_or([0.0; 2], |curve| curve.tangent(parameter))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cubic_visitor_stops_at_the_first_chord() {
        let cubic = [[0.0, 0.0], [0.0, 100.0], [100.0, 100.0], [100.0, 0.0]];
        let tolerance = 1e-12;
        assert_eq!(flatten_cubic(cubic, tolerance).len(), 4097);
        let mut visited = 0;
        let result = visit_cubic(cubic, tolerance, |[start, _]| {
            visited += 1;
            ControlFlow::Break(start)
        });
        assert_eq!(result, ControlFlow::Break([0.0, 0.0]));
        assert_eq!(visited, 1);
    }

    #[test]
    fn inline_and_spilled_storage_compare_and_flatten_identically() {
        let draw = |builder: &mut PathBuilder| {
            builder
                .move_to([0.0, 0.0])
                .line_to([5.0, 0.0])
                .quad_to([8.0, 2.0], [5.0, 5.0])
                .cubic_to([2.0, 8.0], [-4.0, 6.0], [-1.0, 4.0])
                .close()
                .arc([20.0, 12.0], 4.0, 0.0, 1.0);
        };
        let mut inline = PathBuilder::new();
        draw(&mut inline);
        let inline = inline.build();
        assert!(matches!(inline.points, InlineBuffer::Inline { .. }));
        assert!(matches!(inline.verbs, InlineBuffer::Inline { .. }));
        assert!(matches!(inline.contours, InlineBuffer::Inline { .. }));

        let mut forced_heap = PathBuilder::new();
        for _ in 0..16 {
            forced_heap
                .move_to([0.0; 2])
                .cubic_to([1.0; 2], [2.0; 2], [3.0; 2]);
        }
        forced_heap.clear();
        draw(&mut forced_heap);
        let forced_heap = forced_heap.build();
        assert!(matches!(forced_heap.points, InlineBuffer::Heap(_)));
        assert!(matches!(forced_heap.verbs, InlineBuffer::Heap(_)));
        assert!(matches!(forced_heap.contours, InlineBuffer::Heap(_)));
        assert_eq!(inline, forced_heap);
        let flatten = |path: &VectorPath| {
            let mut edges = Vec::new();
            path.flatten(0.25, |edge| edges.push(edge));
            edges
        };
        assert_eq!(flatten(&inline), flatten(&forced_heap));
    }
}
