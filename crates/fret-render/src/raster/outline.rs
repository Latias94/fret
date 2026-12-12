use skrifa::outline::{DrawSettings, OutlineGlyph, OutlinePen};
use zeno::{Bounds, Mask, Origin, Point, Scratch, Style, Transform, Vector, Verb};

use crate::font::EMBOLDEN_MITER_LIMIT;

use super::{MAX_RASTER_EXTENT, RasterImage, RasterPlacement};

// Leave headroom before converting device coordinates to Zeno's fixed-point representation.
const MAX_COORDINATE: f32 = 65_536.0;

#[derive(Default)]
pub(super) struct OutlinePath {
    pub(super) points: Vec<Point>,
    pub(super) verbs: Vec<Verb>,
    limit: Option<usize>,
    exhausted: bool,
}

impl OutlinePen for OutlinePath {
    fn move_to(&mut self, x: f32, y: f32) {
        self.push(Verb::MoveTo, &[Point::new(x, y)]);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.push(Verb::LineTo, &[Point::new(x, y)]);
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.push(Verb::QuadTo, &[Point::new(cx, cy), Point::new(x, y)]);
    }

    fn curve_to(&mut self, cx: f32, cy: f32, dx: f32, dy: f32, x: f32, y: f32) {
        self.push(
            Verb::CurveTo,
            &[Point::new(cx, cy), Point::new(dx, dy), Point::new(x, y)],
        );
    }

    fn close(&mut self) {
        self.push(Verb::Close, &[]);
    }
}

impl OutlinePath {
    fn push(&mut self, verb: Verb, points: &[Point]) {
        if self.exhausted {
            return;
        }
        if self
            .limit
            .is_some_and(|limit| self.work() + points.len() + 1 > limit)
        {
            self.exhausted = true;
            return;
        }
        self.points.extend_from_slice(points);
        self.verbs.push(verb);
    }

    pub(super) fn work(&self) -> usize {
        self.points.len() + self.verbs.len()
    }

    pub(super) fn draw(&mut self, glyph: &OutlineGlyph<'_>, settings: DrawSettings<'_>) -> bool {
        self.points.clear();
        self.verbs.clear();
        self.exhausted = false;
        glyph.draw(settings, self).is_ok()
    }

    pub(super) fn draw_bounded(
        &mut self,
        glyph: &OutlineGlyph<'_>,
        settings: DrawSettings<'_>,
        limit: usize,
    ) -> Option<bool> {
        self.limit = Some(limit);
        let drawn = self.draw(glyph, settings);
        self.limit = None;
        (!self.exhausted).then_some(drawn)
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
        let (incoming_len, outgoing_len) = (incoming.length(), outgoing.length());
        let (a, b) = (
            incoming * incoming_len.recip(),
            outgoing * outgoing_len.recip(),
        );
        let cosine = a.x * b.x + a.y * b.y;
        let normal = Vector::new(a.y + b.y, -a.x - b.x);
        let offset = if cosine > -0.9396 {
            normal * (orientation * strength / (1.0 + cosine))
        } else {
            Vector::ZERO
        };
        // Two corners may move toward each other. Limit each to half the shorter
        // incident edge so the ends of a tiny counter cannot cross along that edge.
        let limit = (0.5 * incoming_len.min(outgoing_len)).min(EMBOLDEN_MITER_LIMIT * strength);
        let length = offset.length();
        let offset = if length > limit {
            offset * (limit / length)
        } else {
            offset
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FontSource, font::EMBOLDEN_STRENGTH_EM};
    use zeno::{Fill, Stroke};

    #[test]
    fn bold_fill_and_stroke_keep_a_tiny_counter_inside_its_original_edges() {
        let mut path = OutlinePath::default();
        for contour in [
            [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)],
            [(4.0, 4.0), (4.0, 4.5), (4.5, 4.5), (4.5, 4.0)],
        ] {
            let [(x, y), rest @ ..] = contour;
            path.move_to(x, y);
            for (x, y) in rest {
                path.line_to(x, y);
            }
            path.close();
        }
        path.embolden(1.0);
        let counter = &path.points[4..];
        assert!(signed_area(counter) < 0.0);
        for &point in counter {
            assert!((5.0..5.5).contains(&point.x) && (5.0..5.5).contains(&point.y));
        }
        let mut scratch = Scratch::new();
        let mut image = RasterImage::new();
        for style in [Style::Fill(Fill::NonZero), Style::Stroke(Stroke::new(1.0))] {
            assert!(path.mask(
                &mut scratch,
                style,
                Transform::IDENTITY,
                Vector::ZERO,
                &mut image
            ));
            assert!(image.data.iter().any(|&coverage| coverage > 0));
        }
    }

    #[test]
    fn acute_miter_stays_inside_the_shared_pre_skew_damage_bound() {
        let original = [
            Point::new(0.0, 0.0),
            Point::new(200.0, 40.0),
            Point::new(0.0, 80.0),
        ];
        let mut points = original;
        let em = 256.0;
        let strength = em * EMBOLDEN_STRENGTH_EM;
        expand_contour(&mut points, strength, 1.0);
        let source = FontSource {
            data: &[],
            index: 0,
            normalized_coords: &[],
            embolden: true,
            skew_degrees: None,
        };
        let bound = em * source.embolden_outset_em();
        assert!(points[1].x - original[1].x > em / 16.0);
        for (original, bold) in original.into_iter().zip(points) {
            let delta = bold - original;
            assert!(delta.x.abs() <= bound && delta.y.abs() <= bound);
        }
    }
}
