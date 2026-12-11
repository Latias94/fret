use std::collections::BTreeMap;

use fret_core::{
    NodeId, UiTree,
    paint::{TextGlyphRun, inspect_text_runs},
    text::TextLayoutCache,
};
use fret_render::{
    ClipShape, DrawCmd, DrawList, FontResolver, GlyphRunSource, PixelSnap, Rect,
    raster::{GlyphRaster, GlyphRasterizer, MAX_MASK_EXTENT},
};

use super::{Measurements, OracleFinding, OracleStatus, OracleVerdict, presents_public_text};

#[derive(Debug, Default)]
pub struct DescenderCheck {
    pub sampled_glyphs: usize,
    pub findings: Vec<OracleFinding>,
}

/// Checks public filled and stroked glyphs against the bottom of their own painted text clip.
/// Supply the unmodified surface frame so text-run ownership can be recovered by Core.
pub fn inspect_glyph_descenders(
    tree: &UiTree,
    root: NodeId,
    text: &mut TextLayoutCache,
    draw: &DrawList,
    dpi: f32,
) -> DescenderCheck {
    let dpi = tree.surface_mapping(root).map_or(dpi, |map| map.scale());
    let mut sampled_glyphs = 0;
    let mut breaches = BTreeMap::<NodeId, Breach>::new();
    let mut cursor = DrawCursor::default();
    let mut rasterizer = GlyphRasterizer::default();
    let mut image = Default::default();
    inspect_text_runs(tree, root, text, draw, dpi, |node, run, fonts| {
        let public_ink = cursor.advance(draw, &run);
        if !public_ink || !presents_public_text(tree, node) || tree.is_exiting_subtree(node) {
            return;
        }
        let explicit_clip_y = tree.clip_axes(node)[1];
        if !explicit_clip_y && tree.text_edit(node).is_none() {
            return;
        }
        let Some((outer, affine)) = tree.bounds(node).zip(run.affine()) else {
            return;
        };
        let snap = PixelSnap::new(dpi, affine);
        let Some(clip) = cursor.own_clip(outer, snap, explicit_clip_y) else {
            return;
        };
        let Some(raster) = GlyphRaster::screen(dpi, affine) else {
            return;
        };
        let tolerance = 0.5 / snap.map_or(dpi, |snap| snap.density()[1]);
        let edge = clip.y + clip.height;
        for &glyph in run.glyphs {
            let mut glyph = glyph;
            glyph.x += run.offset[0];
            glyph.y += run.offset[1];
            let Some(placement) = raster.placement(glyph, run.stroke_width) else {
                continue;
            };
            let Some(font) = fonts.resolve_font(glyph.key.font_id) else {
                continue;
            };
            let Some(bitmap) = rasterizer
                .scale(draw.font_scope(), font, placement.variant, MAX_MASK_EXTENT)
                .and_then(|mut scaled| scaled.render_into(&mut image))
            else {
                continue;
            };
            let ink = placement.bounds(bitmap.bounds);
            if !run.reaches_clip(ink) {
                continue;
            }
            sampled_glyphs += 1;
            let baseline = placement.bounds(Rect::default()).y;
            let ink_bottom = ink.y + ink.height;
            let overflow = ink_bottom - edge;
            if ink_bottom > baseline + tolerance
                && baseline <= edge + tolerance
                && overflow > tolerance
            {
                let breach = Breach {
                    ink,
                    clip,
                    baseline,
                    overflow,
                };
                breaches
                    .entry(node)
                    .and_modify(|known| {
                        if breach.overflow > known.overflow {
                            *known = breach;
                        }
                    })
                    .or_insert(breach);
            }
        }
    });
    DescenderCheck {
        sampled_glyphs,
        findings: breaches
            .into_iter()
            .map(|(node, breach)| breach.finding(tree, node))
            .collect(),
    }
}

#[derive(Clone, Copy)]
struct Breach {
    ink: Rect,
    clip: Rect,
    baseline: f32,
    overflow: f32,
}

impl Breach {
    fn finding(self, tree: &UiTree, node: NodeId) -> OracleFinding {
        let mut finding = OracleFinding::new(
            "glyph_descender_self_clip",
            OracleVerdict::Fail,
            OracleStatus::Enforced,
            format!("Glyph ink extends {:.2}px below the node's own text clip. Give the text more vertical space or let its box stretch.", self.overflow),
            Measurements::GlyphDescender {
                ink: self.ink,
                own_clip: self.clip,
                baseline: self.baseline,
            },
        ).at(tree, node);
        finding.overflow_px = Some([0.0, 0.0, 0.0, self.overflow]);
        finding
    }
}

#[derive(Default)]
pub(super) struct DrawCursor {
    command: usize,
    transform_depth: usize,
    clips: Vec<(usize, ClipShape)>,
}

impl DrawCursor {
    pub(super) fn index(&self) -> usize {
        self.command - 1
    }

    // Core supplies the owner and glyph slice. Walk the same command stream to associate
    // the active clip scopes and distinguish the real glyph pass from its shadow.
    pub(super) fn advance(&mut self, draw: &DrawList, run: &TextGlyphRun<'_>) -> bool {
        for command in &draw.commands()[self.command..] {
            self.command += 1;
            match *command {
                DrawCmd::PushClip(shape) => self.clips.push((self.transform_depth, shape)),
                DrawCmd::PopClip => {
                    self.clips.pop();
                }
                DrawCmd::PushTransform(_) => self.transform_depth += 1,
                DrawCmd::PopTransform => self.transform_depth -= 1,
                DrawCmd::GlyphRun {
                    source,
                    offset,
                    stroke_width,
                    color,
                    tint_color_glyphs,
                } if color.a > 0.0 && offset == run.offset && stroke_width == run.stroke_width => {
                    let (start, count) = match source {
                        GlyphRunSource::Text { start, count }
                        | GlyphRunSource::PrivateText { start, count } => {
                            (start as usize, count as usize)
                        }
                        GlyphRunSource::Icon { .. } => continue,
                    };
                    if draw
                        .glyphs()
                        .get(start..start.saturating_add(count))
                        .is_some_and(|glyphs| std::ptr::eq(glyphs, run.glyphs))
                    {
                        return matches!(source, GlyphRunSource::Text { .. }) && !tint_color_glyphs;
                    }
                }
                _ => {}
            }
        }
        false
    }

    fn own_clip(&self, outer: Rect, snap: Option<PixelSnap>, explicit_y: bool) -> Option<Rect> {
        // Text clips are the innermost box scopes in the glyph's transform. Both the
        // optional editor content clip and the padding clip start with the node's box.
        let mut clips = self.clips.iter().rev().map_while(|&(depth, shape)| {
            let ClipShape::Box(shape) = shape else {
                return None;
            };
            (depth == self.transform_depth && shape.bounds == outer).then(|| shape.resolve(snap))
        });
        let top = clips.next()?;
        let clip = if !top.axes[1] && explicit_y {
            // An explicitly clipped text box can have an inner horizontal editor clip.
            clips.next()?
        } else {
            top
        };
        (clip.axes[1] && !clip.is_empty()).then_some(clip.bounds)
    }
}
