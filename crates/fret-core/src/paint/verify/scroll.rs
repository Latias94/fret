use fret_render::{
    Affine2d, BorderWidths, ClipBox, ClipShape, Color, DrawCmd, DrawList, QuadPaint, Rect, SnapMode,
};

use crate::{
    NodeId, TreeId,
    spatial::{PixelGrid, snap_world},
};

#[derive(Debug, Default, PartialEq)]
pub(super) struct Visible {
    clips: Vec<Clip>,
    quads: Vec<Quad>,
}

#[derive(Debug, PartialEq)]
struct Clip {
    shape: ClipBox,
    translation: [f32; 2],
    parent: Option<usize>,
}

#[derive(Debug, PartialEq)]
struct Quad {
    bounds: Rect,
    translation: [f32; 2],
    fill: Color,
    border: BorderWidths,
    paint: QuadPaint,
    opacity: f32,
    clip: Option<usize>,
}

impl Visible {
    pub(super) fn check(&self, other: &Self, context: (TreeId, NodeId, f32)) {
        assert_eq!(
            self.clips.len(),
            other.clips.len(),
            "live scroll clip count: {context:?}"
        );
        for (index, (cached, fresh)) in self.clips.iter().zip(&other.clips).enumerate() {
            assert_eq!(cached, fresh, "live scroll clip {index}: {context:?}");
        }
        assert_eq!(
            self.quads.len(),
            other.quads.len(),
            "live scroll visible quad count: {context:?}"
        );
        for (index, (cached, fresh)) in self.quads.iter().zip(&other.quads).enumerate() {
            assert_eq!(
                cached, fresh,
                "live scroll visible quad {index}: {context:?}"
            );
        }
    }
}

/// Resolves transforms and clips without the extractor's anchor or overscan rules.
/// This stream retains ordered, conservatively visible quads and their exact clip chains.
pub(super) fn visible(
    list: &DrawList,
    offsets: &[(usize, [f32; 2])],
    grid: Option<PixelGrid>,
    viewport: Rect,
) -> Option<Visible> {
    let mut result = Visible::default();
    let mut offsets = offsets.iter().peekable();
    let mut transforms = Vec::new();
    let mut clips = Vec::new();
    let mut translation = [0.0; 2];
    let mut parent = None;
    let mut scissor = Some(viewport);
    for (index, command) in list.commands().iter().enumerate() {
        let offset = offsets.next_if(|(command, _)| *command == index);
        if offset.is_some() && !matches!(command, DrawCmd::PushTransform(_)) {
            return None;
        }
        let world = Affine2d::translation(translation);
        let snap = || grid.and_then(|grid| snap_world(grid, world));
        match *command {
            DrawCmd::PushTransform(id) => {
                let &matrix = list.transform(id)?;
                let local = [matrix[3][0], matrix[3][1]];
                if list.transform_snap(id) != Some(SnapMode::Pixel)
                    || matrix != Affine2d::translation(local).matrix()
                {
                    return None;
                }
                transforms.push(translation);
                let local = offset.map_or(local, |&(_, live)| live);
                translation = std::array::from_fn(|axis| translation[axis] + local[axis]);
            }
            DrawCmd::PopTransform => translation = transforms.pop()?,
            DrawCmd::PushClip(ClipShape::Box(shape)) => {
                clips.push((parent, scissor));
                let contour = shape.resolve(snap());
                scissor = scissor.and_then(|clip| clip.intersection(contour.coarse_bounds(world)));
                let current = result.clips.len();
                result.clips.push(Clip {
                    shape,
                    translation,
                    parent,
                });
                parent = Some(current);
            }
            DrawCmd::PopClip => (parent, scissor) = clips.pop()?,
            DrawCmd::SdfQuad {
                bounds,
                fill,
                border_width,
                paint,
                opacity,
            } => {
                let paint = if let Some(id) = paint {
                    let paint = *list.quad_paint(id)?;
                    if paint.decoration.is_some() || list.quad_gradient(id).is_some() {
                        return None;
                    }
                    paint
                } else {
                    QuadPaint::default()
                };
                let overlaps = |rect: Rect| {
                    scissor.is_some_and(|clip| {
                        clip.intersection(rect.translated(translation).outset(border_width, 0.0))
                            .is_some()
                    })
                };
                if overlaps(bounds) || snap().is_some_and(|snap| overlaps(snap.rect(bounds))) {
                    result.quads.push(Quad {
                        bounds,
                        translation,
                        fill,
                        border: border_width,
                        paint,
                        opacity,
                        clip: parent,
                    });
                }
            }
            _ => return None,
        }
    }
    (offsets.next().is_none() && transforms.is_empty() && clips.is_empty()).then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_offset_changes_the_visible_quad_inside_the_stationary_clip() {
        let mut list = DrawList::new();
        let viewport = Rect::new(0.0, 0.0, 100.0, 20.0);
        list.push(DrawCmd::PushClip(ClipShape::rect(viewport)));
        let slot = list.commands().len();
        list.push_transform(Affine2d::IDENTITY.matrix());
        for fill in [Color::BLACK, Color::WHITE] {
            let y = if fill == Color::BLACK { 0.0 } else { 40.0 };
            list.push_quad(
                Rect::new(0.0, y, 100.0, 20.0),
                fill,
                BorderWidths::default(),
                1.0,
                QuadPaint::default(),
            );
        }
        list.push(DrawCmd::PopTransform);
        list.push(DrawCmd::PopClip);
        let anchor = visible(&list, &[(slot, [0.0, 0.0])], None, viewport).unwrap();
        let shifted = visible(&list, &[(slot, [0.0, -40.0])], None, viewport).unwrap();
        assert_eq!(anchor.clips, shifted.clips);
        assert_eq!(anchor.quads.len(), 1);
        assert_eq!(shifted.quads.len(), 1);
        assert_eq!(anchor.quads[0].fill, Color::BLACK);
        assert_eq!(shifted.quads[0].fill, Color::WHITE);
    }
}
