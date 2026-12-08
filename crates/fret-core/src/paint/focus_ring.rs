use fret_render::{ClipContour, Homography2d, PixelSnap, QuadDecoration, Rect};

use crate::spatial::TransformSpace;

#[derive(Debug)]
pub(super) struct FocusClip {
    pub contour: ClipContour<'static>,
    pub inverse: Option<Homography2d>,
}

/// Returns the inset offset needed for the outward ring to fit active box clips.
pub(super) fn inset_offset(
    decoration: &QuadDecoration,
    bounds: Rect,
    world: TransformSpace,
    snap: Option<PixelSnap>,
    clips: &[FocusClip],
) -> Option<f32> {
    let width = decoration.ring_width;
    let offset = decoration.ring_offset;
    let far = width + offset;
    if decoration.ring_color.a <= 0.0
        || width <= 0.0
        || far <= 0.0
        || ![width, offset, far].into_iter().all(f32::is_finite)
    {
        return None;
    }
    let bounds = snap.map_or(bounds, |snap| snap.rect(bounds));
    let density = snap
        .map(PixelSnap::density)
        .and_then(|[x, y]| (x == y && x.is_finite() && x > 0.0).then(|| f64::from(x)));
    let outer_edge = |offset: f32| {
        density.map_or(offset + width, |density| {
            let near = (f64::from(offset) * density).round();
            let far = ((f64::from(offset) + f64::from(width)) * density).round();
            (far.max(near + 1.0) / density) as f32
        })
    };
    let fits = |outset: f32| {
        let x = bounds.x - outset;
        let y = bounds.y - outset;
        let right = (bounds.x + bounds.width) + outset;
        let bottom = (bounds.y + bounds.height) + outset;
        [[x, y], [right, y], [right, bottom], [x, bottom]]
            .into_iter()
            .all(|point| {
                world.point(point).is_some_and(|surface| {
                    clips.iter().all(|clip| {
                        clip.inverse
                            .and_then(|inverse| inverse.point(surface))
                            .is_some_and(|point| clip.contour.contains(point))
                    })
                })
            })
    };
    if fits(outer_edge(offset)) {
        return None;
    }
    // Leave rings on completely offscreen nodes untouched so existing clip culling stays intact.
    let intersects_clips = {
        let x = bounds.x;
        let y = bounds.y;
        let right = bounds.x + bounds.width;
        let bottom = bounds.y + bounds.height;
        let cx = f32::midpoint(x, right);
        let cy = f32::midpoint(y, bottom);
        [[x, y], [right, y], [right, bottom], [x, bottom], [cx, cy]]
            .into_iter()
            .any(|point| {
                world.point(point).is_some_and(|surface| {
                    clips.iter().all(|clip| {
                        clip.inverse
                            .and_then(|inverse| inverse.point(surface))
                            .is_some_and(|point| clip.contour.contains(point))
                    })
                })
            })
    };
    if !intersects_clips {
        return None;
    }

    let gap = offset.max(0.0);
    let room = bounds.width.min(bounds.height) * 0.5 - width;
    let gap = gap.min(room.max(0.0));
    let fits_inset = |gap: f32| fits(outer_edge(-gap - width));
    if fits_inset(gap) || room <= gap || !fits_inset(room) {
        return Some(-gap - width);
    }
    // A flush rectangular control may need extra inset to clear a rounded clip corner.
    let (mut low, mut high) = (gap, room);
    for _ in 0..8 {
        let mid = f32::midpoint(low, high);
        if fits_inset(mid) {
            high = mid;
        } else {
            low = mid;
        }
    }
    Some(-high - width)
}
