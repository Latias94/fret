use fret_render::{
    Affine2d, ClipContour, DrawCmd, DrawList, GlyphModulation, GlyphRunSource, Homography2d,
    PixelSnap, PositionedGlyph, Rect, SnapMode,
};

use super::{ExtractionHooks, PaintCache, extract};
use crate::{NodeId, UiTree, spatial::TransformSpace, text::TextLayoutCache};

/// Visits text runs and their effective clips in the supplied surface frame.
/// Replays extraction once to recover command ownership without adding it to `DrawList`.
/// Supply a draw list extracted from the current tree without a custom paint overlay.
pub fn inspect_text_runs(
    tree: &UiTree,
    root: NodeId,
    text: &mut TextLayoutCache,
    draw: &DrawList,
    scale: f32,
    mut visit: impl FnMut(NodeId, TextGlyphRun<'_>, &TextLayoutCache),
) {
    if draw.glyphs().is_empty() {
        return;
    }
    let mut spans = Vec::new();
    let mut replay = DrawList::new();
    extract::<false>(
        tree,
        root,
        text,
        &mut PaintCache::new(),
        scale,
        &mut replay,
        ExtractionHooks {
            text_spans: Some(&mut spans),
            ..Default::default()
        },
    );
    if draw.font_scope() != replay.font_scope() || draw.fingerprint() != replay.fingerprint() {
        return;
    }

    let mut spans = spans.into_iter().peekable();
    let mut transforms = vec![(TransformSpace::IDENTITY, SnapMode::Pixel)];
    let mut clips: Vec<ActiveClip<'_>> = Vec::new();
    let mapping = tree.surface_mapping(root);
    let scale = mapping.map_or(scale, |map| map.scale());
    let surface = mapping.map_or_else(
        || {
            tree.layout_view(root)
                .map_or(ClipContour::UNBOUNDED, |viewport| {
                    let [width, height] = viewport.size;
                    Rect::new(0.0, 0.0, width, height)
                })
        },
        |map| {
            let physical = map.physical_content_rect();
            Rect::new(
                physical.x / scale,
                physical.y / scale,
                physical.width / scale,
                physical.height / scale,
            )
        },
    );
    for (index, command) in draw.commands().iter().enumerate() {
        if spans.peek().is_some_and(|(_, span)| index == span.end) {
            spans.next();
        }
        let Some((node, span)) = spans.peek() else {
            break;
        };
        let Some(&(world, mode)) = transforms.last() else {
            break;
        };
        let effective_clip = clips.last().map_or(surface, |clip| clip.bounds);
        match *command {
            DrawCmd::PushTransform(id) => {
                let Some((&matrix, snap)) = draw.transform(id).zip(draw.transform_snap(id)) else {
                    break;
                };
                transforms.push((
                    world.compose(TransformSpace::Projective(matrix)),
                    mode.inherit(snap),
                ));
            }
            DrawCmd::PopTransform => {
                transforms.pop();
            }
            DrawCmd::PushClip(shape) => {
                let affine = world.snap_affine();
                let snap = affine
                    .filter(|_| mode == SnapMode::Pixel)
                    .and_then(|affine| PixelSnap::with_origin(scale, affine, draw.pixel_origin()));
                let Some(contour) = draw.resolve_clip(shape, snap) else {
                    break;
                };
                let projection = affine.map_or(world, TransformSpace::Affine);
                let bounds = projection
                    .contour_bounds(contour)
                    .and_then(|bounds| effective_clip.intersection(bounds))
                    .unwrap_or_default();
                clips.push(ActiveClip {
                    contour,
                    bounds,
                    inverse: world.homography().inverse(),
                });
            }
            DrawCmd::PopClip => {
                clips.pop();
            }
            DrawCmd::GlyphRun {
                source:
                    source @ (GlyphRunSource::Text { start, count }
                    | GlyphRunSource::PrivateText { start, count }),
                color,
                offset,
                stroke_width,
                ..
            } if span.contains(&index) && color.a > 0.0 && effective_clip.width > 0.0 => {
                let start = start as usize;
                visit(
                    *node,
                    TextGlyphRun {
                        glyphs: &draw.glyphs()[start..start + count as usize],
                        modulations: draw.glyph_modulations(source),
                        offset,
                        stroke_width,
                        world,
                        effective_clip,
                        clips: &clips,
                    },
                    text,
                );
            }
            _ => {}
        }
    }
}

/// The glyph slice and paint geometry of one text command in a full surface frame.
#[derive(Debug)]
pub struct TextGlyphRun<'a> {
    /// Positioned glyphs in the frame's paint order.
    pub glyphs: &'a [PositionedGlyph],
    /// Paint scales in glyph order when the frame uses per-glyph modulation.
    pub modulations: Option<&'a [GlyphModulation]>,
    /// Command translation in logical pixels before the active transform.
    pub offset: [f32; 2],
    /// Stroke thickness in logical pixels, or zero for fill-only glyphs.
    pub stroke_width: f32,
    world: TransformSpace,
    effective_clip: Rect,
    clips: &'a [ActiveClip<'a>],
}

impl TextGlyphRun<'_> {
    /// The planar affine transform used to paint the glyphs, when available.
    pub fn affine(&self) -> Option<Affine2d> {
        self.world.snap_affine()
    }

    /// Checks whether local ink bounds can reach the surface through the active clip stack.
    pub fn reaches_clip(&self, bounds: Rect) -> bool {
        self.world
            .bounds(bounds)
            .and_then(|bounds| self.effective_clip.intersection(bounds))
            .is_some_and(|bounds| self.clips.iter().all(|clip| clip.intersects(bounds)))
    }
}

#[derive(Debug)]
struct ActiveClip<'a> {
    contour: ClipContour<'a>,
    bounds: Rect,
    inverse: Option<Homography2d>,
}

impl ActiveClip<'_> {
    fn intersects(&self, bounds: Rect) -> bool {
        self.inverse
            .and_then(|inverse| inverse.bounds(bounds))
            .is_some_and(|bounds| self.contour.intersects_rect(bounds))
    }
}
