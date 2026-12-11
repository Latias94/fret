use skrifa::outline::{DrawSettings, OutlineGlyph, OutlinePen};
use zeno::{Bounds, Mask, Origin, Point, Scratch, Style, Transform, Vector, Verb};

use super::{MAX_RASTER_EXTENT, RasterImage, RasterPlacement};

// Leave headroom before converting device coordinates to Zeno's fixed-point representation.
const MAX_COORDINATE: f32 = 65_536.0;

#[derive(Default)]
pub(super) struct OutlinePath {
    pub(super) points: Vec<Point>,
    pub(super) verbs: Vec<Verb>,
}

impl OutlinePen for OutlinePath {
    fn move_to(&mut self, x: f32, y: f32) {
        self.points.push(Point::new(x, y));
        self.verbs.push(Verb::MoveTo);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.points.push(Point::new(x, y));
        self.verbs.push(Verb::LineTo);
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.points.extend([Point::new(cx, cy), Point::new(x, y)]);
        self.verbs.push(Verb::QuadTo);
    }

    fn curve_to(&mut self, cx: f32, cy: f32, dx: f32, dy: f32, x: f32, y: f32) {
        self.points
            .extend([Point::new(cx, cy), Point::new(dx, dy), Point::new(x, y)]);
        self.verbs.push(Verb::CurveTo);
    }

    fn close(&mut self) {
        self.verbs.push(Verb::Close);
    }
}

impl OutlinePath {
    pub(super) fn draw(&mut self, glyph: &OutlineGlyph<'_>, settings: DrawSettings<'_>) -> bool {
        self.points.clear();
        self.verbs.clear();
        glyph.draw(settings, self).is_ok()
    }

    pub(super) fn data(&self) -> (&[Point], &[Verb]) {
        (&self.points, &self.verbs)
    }

    pub(super) fn bounds(&self, transform: Transform) -> Option<Bounds> {
        point_bounds(
            self.points
                .iter()
                .map(|&point| transform.transform_point(point)),
        )
    }

    pub(super) fn mask(
        &self,
        scratch: &mut Scratch,
        style: Style<'_>,
        transform: Transform,
        offset: Vector,
        image: &mut RasterImage,
    ) -> bool {
        if self
            .bounds(transform.then_translate(offset.x, offset.y))
            .is_none()
        {
            return false;
        }
        let mut mask = Mask::with_scratch(self.data(), scratch);
        let mut len = None;
        mask.origin(Origin::BottomLeft)
            .style(style)
            .transform(Some(transform))
            .offset(offset)
            .render_offset(offset)
            .inspect(|_, w, h| {
                if w > 0 && h > 0 && w <= MAX_RASTER_EXTENT && h <= MAX_RASTER_EXTENT {
                    len = Some(w as usize * h as usize);
                }
            });
        let Some(len) = len else { return false };
        image.clear();
        image.data.resize(len, 0);
        image.placement = RasterPlacement::from_mask(mask.render_into(&mut image.data, None));
        true
    }

    /// Expands contours while keeping the original pen and advance. The dominant
    /// winding determines the outward normal, so counters contract as ink grows.
    pub(super) fn embolden(&mut self, strength: f32) {
        let contours = || {
            let mut point = 0;
            let mut start = 0;
            self.verbs.iter().filter_map(move |verb| match verb {
                Verb::Close => Some(std::mem::replace(&mut start, point)..point),
                _ => {
                    point += match verb {
                        Verb::MoveTo | Verb::LineTo => 1,
                        Verb::QuadTo => 2,
                        Verb::CurveTo => 3,
                        Verb::Close => 0,
                    };
                    None
                }
            })
        };
        let area = contours()
            .map(|range| signed_area(&self.points[range]))
            .sum::<f32>();
        let orientation = if area < 0.0 { -1.0 } else { 1.0 };
        for contour in contours() {
            expand_contour(&mut self.points[contour], strength, orientation);
        }
    }
}

pub(super) fn point_bounds(points: impl IntoIterator<Item = Point>) -> Option<Bounds> {
    let mut points = points.into_iter();
    let first = points.next()?;
    let mut bounds = Bounds::new(first, first);
    for point in std::iter::once(first).chain(points) {
        if !(point.x.abs() <= MAX_COORDINATE && point.y.abs() <= MAX_COORDINATE) {
            return None;
        }
        bounds.min.x = bounds.min.x.min(point.x);
        bounds.min.y = bounds.min.y.min(point.y);
        bounds.max.x = bounds.max.x.max(point.x);
        bounds.max.y = bounds.max.y.max(point.y);
    }
    Some(bounds)
}

pub(super) fn signed_area(points: &[Point]) -> f32 {
    let Some(&last) = points.last() else {
        return 0.0;
    };
    std::iter::once(last)
        .chain(points.iter().copied())
        .zip(points)
        .map(|(a, b)| a.x * b.y - a.y * b.x)
        .sum()
}

fn expand_contour(points: &mut [Point], strength: f32, orientation: f32) {
    let count = points.len();
    let prev = |i| (i + count - 1) % count;
    let next = |i| (i + 1) % count;
    let Some(start) = (0..count).find(|&i| points[i] != points[prev(i)]) else {
        return;
    };
    let first = points[start];
    let mut prior = points[prev(start)];
    let mut index = start;
    loop {
        let point = points[index];
        let mut end = next(index);
        while end != start && points[end] == point {
            end = next(end);
        }
        let after = if end == start { first } else { points[end] };
        let incoming = point - prior;
        let outgoing = after - point;
        let (a, b) = (incoming.length(), outgoing.length());
        let (a, b) = (incoming * a.recip(), outgoing * b.recip());
        let cosine = a.x * b.x + a.y * b.y;
        let normal = Vector::new(a.y + b.y, -a.x - b.x);
        let offset = if cosine > -0.9396 {
            normal * (orientation * strength / (1.0 + cosine))
        } else {
            Vector::ZERO
        };
        let offset = offset + Vector::new(strength, strength);
        while index != end {
            points[index] = points[index] + offset;
            index = next(index);
        }
        if end == start {
            break;
        }
        prior = point;
    }
}
