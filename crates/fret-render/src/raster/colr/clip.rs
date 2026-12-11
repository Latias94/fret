use std::ops::Range;

use smallvec::SmallVec;
use zeno::{Bounds, Verb};

use super::super::outline::{OutlinePath, point_bounds, signed_area};

struct Contour {
    points: Range<usize>,
    segments: Range<usize>,
    bounds: Bounds,
    clockwise: bool,
}

/// Zeno integrates signed coverage before applying the fill rule. Opposite
/// windings on either side of a shared edge can cancel within one pixel.
/// Match windings when the control bounds prove the contours have disjoint
/// interiors, which preserves holes and overlaps in the authored geometry.
pub(super) fn orient_disjoint_contours(path: &mut OutlinePath) {
    // Bound the pairwise check for elaborate glyphs.
    const MAX_CONTOURS: usize = 32;
    let mut contours = SmallVec::<[Contour; 8]>::new();
    let mut start = 0;
    let mut first = 0;
    let mut point = 0;
    for (index, verb) in path.verbs.iter().enumerate() {
        point += match verb {
            Verb::MoveTo | Verb::LineTo => 1,
            Verb::QuadTo => 2,
            Verb::CurveTo => 3,
            Verb::Close => {
                if contours.len() == MAX_CONTOURS {
                    return;
                }
                let points = &path.points[first..point];
                let Some(bounds) = point_bounds(points.iter().copied()) else {
                    return;
                };
                contours.push(Contour {
                    points: first..point,
                    segments: start + 1..index,
                    bounds,
                    clockwise: signed_area(points) < 0.0,
                });
                start = index + 1;
                first = point;
                0
            }
        };
    }
    let Some(reference) = contours.first() else {
        return;
    };
    let clockwise = reference.clockwise;
    if start != path.verbs.len()
        || contours
            .iter()
            .all(|contour| contour.clockwise == clockwise)
        || contours.iter().enumerate().any(|(i, a)| {
            contours[..i].iter().any(|b| {
                a.bounds.min.x < b.bounds.max.x
                    && b.bounds.min.x < a.bounds.max.x
                    && a.bounds.min.y < b.bounds.max.y
                    && b.bounds.min.y < a.bounds.max.y
            })
        })
    {
        return;
    }
    for contour in contours.into_iter().filter(|c| c.clockwise != clockwise) {
        // Reversing both sequences also swaps each cubic's control points.
        path.points[contour.points].reverse();
        path.verbs[contour.segments].reverse();
    }
}
