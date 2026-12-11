use std::collections::BTreeMap;

use fret_core::{
    NodeId, UiTree,
    layout::Direction,
    paint::inspect_text_runs,
    semantics::SemanticsFlags,
    text::{FontWeight, TextContent, TextLayoutCache, TextStyle},
};
use fret_render::{
    Affine2d, BlendMode, ClipShape, Color, DrawCmd, DrawList, FontResolver, GlyphRunSource,
    Homography2d, PixelSnap, Rect,
    raster::{GlyphRaster, GlyphRasterizer, MAX_MASK_EXTENT},
};

use super::{
    CoverageLimit, LayoutSource, Measurements, OracleFinding, OracleStatus, OracleVerdict,
    descenders::DrawCursor,
    visual::{contrast_ratio, over},
};

#[derive(Debug)]
pub struct TextContrastInput<'a> {
    pub tree: &'a UiTree,
    pub node: NodeId,
    pub source: Option<LayoutSource<'a>>,
    pub file_uris: &'a BTreeMap<u32, &'a str>,
    pub viewport: Rect,
    pub paint: &'a TextContrastPaint,
    pub root_font_size: f32,
    pub high_contrast: bool,
}

/// Measures solid paint contrast in linear sRGB. Unsupported paint is reported as
/// unknown instead of assuming a background behind transparent or complex content.
pub fn inspect_text_contrast(input: TextContrastInput<'_>) -> Option<OracleFinding> {
    let TextContrastInput {
        tree,
        node,
        source,
        file_uris,
        viewport,
        paint,
        root_font_size,
        high_contrast,
    } = input;
    let flags = tree.semantic_flags(node);
    if flags.intersects(
        SemanticsFlags::SECRET
            | SemanticsFlags::AGENT_HIDDEN
            | SemanticsFlags::DEBUG_OVERLAY
            | SemanticsFlags::DISABLED,
    ) || !tree.eligibility(node).is_painted()
        || tree.is_exiting_subtree(node)
    {
        return None;
    }
    let content = tree.text_content(node)?;
    let (text, uniform) = match content {
        TextContent::Plain(text) => (text, true),
        TextContent::Rich(rich) => (
            rich.text.as_str(),
            !rich.spans.iter().any(|span| {
                span.color.is_some()
                    || span.background_color.is_some()
                    || span.size.is_some()
                    || span.weight.is_some()
            }),
        ),
    };
    if text.trim().is_empty() {
        return None;
    }
    let style = tree.style(node)?;
    let text_style = tree.text_style(node);
    if style.text_color.a == 0.0
        || text_style
            .is_some_and(|style| style.visible_chars == Some(0) || style.visible_ratio == Some(0.0))
    {
        return None;
    }
    let sample = tree.box_model(node)?.content.intersection(viewport)?;
    let ratio = paint.ratio(
        node,
        uniform
            && text_style.is_none_or(|style| style.text_effect.is_none() && style.stroke.is_none()),
    );
    let default = TextStyle::default();
    let text_style = text_style.unwrap_or(&default);
    let size = text_style
        .resolve(Direction::Ltr, None, root_font_size)
        .font_size;
    let large = size >= 24.0 || (size >= 56.0 / 3.0 && text_style.font_weight >= FontWeight::BOLD);
    let min = match (high_contrast, large) {
        (true, false) => 7.0,
        (false, true) => 3.0,
        _ => 4.5,
    };
    let (verdict, status, message) = match ratio {
        Some(ratio) if ratio >= min => (
            OracleVerdict::Pass,
            OracleStatus::Enforced,
            "Text contrast meets the minimum against the solid backdrop",
        ),
        Some(_) => (
            OracleVerdict::Fail,
            OracleStatus::Enforced,
            "Text contrast is below the minimum against the solid backdrop",
        ),
        None => (
            OracleVerdict::NeedsReview,
            OracleStatus::Measured,
            "Text contrast needs a uniform foreground and a resolved solid backdrop",
        ),
    };
    let mut finding = OracleFinding::new(
        "text_contrast",
        verdict,
        status,
        message,
        Measurements::Contrast {
            ratio,
            min,
            max: None,
        },
    )
    .at(tree, node);
    finding.visual_bounds = Some(sample);
    if ratio.is_none() {
        finding = finding.limited(CoverageLimit::UnknownPaintBackdrop);
    }
    if let Some(source) = source {
        finding.related_spans.extend(source.related(
            node,
            Some("color"),
            "Inspected text color",
            file_uris,
        ));
    }
    Some(finding)
}

/// Paint footprints in the same order as the surface's commands.
#[derive(Debug)]
pub struct TextContrastPaint {
    backdrop: Color,
    paints: Vec<Paint>,
    text: BTreeMap<NodeId, Vec<usize>>,
}

#[derive(Debug)]
struct Paint {
    affected: Rect,
    solid: Option<(Rect, Color)>,
}

#[derive(Clone, Copy)]
struct Clip {
    affected: Rect,
    solid: Rect,
}

impl TextContrastPaint {
    pub fn capture(
        tree: &UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        draw: &DrawList,
        scale: f32,
        viewport: Rect,
        backdrop: Color,
    ) -> Self {
        let mut runs = BTreeMap::new();
        let mut cursor = DrawCursor::default();
        let dpi = tree.surface_mapping(root).map_or(scale, |map| map.scale());
        let mut rasterizer = GlyphRasterizer::default();
        let mut image = Default::default();
        inspect_text_runs(tree, root, text, draw, scale, |node, run, fonts| {
            if !cursor.advance(draw, &run) {
                return;
            }
            let Some(affine) = run.affine() else { return };
            let Some(raster) = GlyphRaster::screen(dpi, affine) else {
                return;
            };
            let mut footprint: Option<Rect> = None;
            for &glyph in run.glyphs {
                let mut glyph = glyph;
                glyph.x += run.offset[0];
                glyph.y += run.offset[1];
                let Some(placement) = raster.placement(glyph, run.stroke_width) else {
                    return;
                };
                let Some(font) = fonts.resolve_font(glyph.key.font_id) else {
                    return;
                };
                let Some(mut scaled) =
                    rasterizer.scale(draw.font_scope(), font, placement.variant, MAX_MASK_EXTENT)
                else {
                    return;
                };
                if let Some(bitmap) = scaled.render_into(&mut image) {
                    let ink = placement.bounds(bitmap.bounds);
                    if run.reaches_clip(ink) {
                        let ink = affine.bounds(ink);
                        footprint = footprint
                            .and_then(|area| area.bounding_union(ink))
                            .or(Some(ink));
                    }
                }
            }
            if let Some(bounds) = footprint {
                let uniform = run.modulations.is_none() && run.stroke_width == 0.0;
                runs.insert(cursor.index(), (node, bounds, uniform));
            }
        });
        Self::from_commands(draw, viewport, backdrop, dpi, runs)
    }

    fn from_commands(
        draw: &DrawList,
        viewport: Rect,
        backdrop: Color,
        dpi: f32,
        runs: BTreeMap<usize, (NodeId, Rect, bool)>,
    ) -> Self {
        let mut result = Self {
            backdrop,
            paints: Vec::new(),
            text: BTreeMap::new(),
        };
        let mut transforms = vec![Homography2d::IDENTITY];
        let mut clips = vec![Clip {
            affected: viewport,
            solid: viewport,
        }];
        let mut isolated = vec![false];
        for (index, command) in draw.commands().iter().enumerate() {
            let &world = transforms.last().expect("root transform");
            let &clip = clips.last().expect("root clip");
            let &complex_layer = isolated.last().expect("root layer");
            let project = |rect: Rect| world.bounds(rect).unwrap_or(clip.affected);
            let axis_aligned = world.0[0][1] == 0.0
                && world.0[1][0] == 0.0
                && world.0[0][2] == 0.0
                && world.0[1][2] == 0.0
                && world.0[2][2] == 1.0;
            let mut text = None;
            let (bounds, solid) = match *command {
                DrawCmd::PushTransform(id) => {
                    transforms.push(world.compose(Homography2d::from_mat4_z0(
                        *draw.transform(id).expect("draw transform"),
                    )));
                    continue;
                }
                DrawCmd::PopTransform => {
                    transforms.pop();
                    continue;
                }
                DrawCmd::PushClip(shape) => {
                    let [[xx, _, _], [_, yy, _], [dx, dy, _]] = world.0;
                    let snap = axis_aligned
                        .then(|| Affine2d::from_cols([xx, 0.0], [0.0, yy], [dx, dy]))
                        .and_then(|affine| PixelSnap::new(dpi, affine));
                    let contour = draw.resolve_clip(shape, snap).expect("draw clip");
                    let outer = clip_rect(project(contour.bounds), contour.axes, clip.affected);
                    let solid = if axis_aligned && matches!(shape, ClipShape::Box(_)) {
                        let radius = contour.radii.into_iter().fold(0.0, f32::max);
                        let inner = clip_rect(
                            project(inset(contour.bounds, [radius; 4])),
                            contour.axes,
                            clip.affected,
                        );
                        clip.solid.intersection(inner).unwrap_or_default()
                    } else {
                        Rect::default()
                    };
                    clips.push(Clip {
                        affected: clip.affected.intersection(outer).unwrap_or_default(),
                        solid,
                    });
                    continue;
                }
                DrawCmd::PopClip => {
                    clips.pop();
                    continue;
                }
                DrawCmd::PushLayer {
                    opacity,
                    blend_mode,
                    color_matrix,
                    ..
                } => {
                    isolated.push(
                        complex_layer
                            || opacity != 1.0
                            || blend_mode != BlendMode::SrcOver
                            || color_matrix.is_some(),
                    );
                    continue;
                }
                DrawCmd::PopLayer => {
                    isolated.pop();
                    continue;
                }
                DrawCmd::SdfQuad {
                    bounds,
                    fill,
                    border_width,
                    paint,
                    opacity,
                } => {
                    let props = paint.and_then(|id| draw.quad_paint(id));
                    let decoration = props.and_then(|paint| draw.decoration(paint.decoration?));
                    let outset = decoration.map_or(0.0, |decoration| {
                        let ring = if decoration.ring_color.a > 0.0 {
                            (decoration.ring_width + decoration.ring_offset).max(0.0)
                        } else {
                            0.0
                        };
                        decoration
                            .shadows
                            .iter()
                            .copied()
                            .map(|shadow| shadow.outer_outset())
                            .fold(ring, f32::max)
                    });
                    let inset_shadow = decoration.is_some_and(|decoration| {
                        decoration
                            .shadows
                            .iter()
                            .any(|shadow| shadow.inset && shadow.color.a > 0.0)
                    });
                    let gradient = paint.is_some_and(|id| draw.quad_gradient(id).is_some())
                        || decoration.is_some_and(|decoration| decoration.gradient.is_some());
                    if opacity <= 0.0 || fill.a <= 0.0 && props.is_none() {
                        continue;
                    }
                    let radius = props.map_or(0.0, |paint| {
                        let corners = paint.corners;
                        [
                            corners.top_left,
                            corners.top_right,
                            corners.bottom_right,
                            corners.bottom_left,
                        ]
                        .into_iter()
                        .fold(0.0, f32::max)
                    });
                    let inset_widths = border_width.sanitized().0.map(|width| width.max(radius));
                    let solid = (axis_aligned
                        && !complex_layer
                        && !gradient
                        && !inset_shadow
                        && fill.a > 0.0)
                        .then(|| {
                            (
                                project(inset(bounds, inset_widths)),
                                Color {
                                    a: fill.a * opacity,
                                    ..fill
                                },
                            )
                        });
                    (project(inset(bounds, [-outset; 4])), solid)
                }
                DrawCmd::GlyphRun {
                    source: GlyphRunSource::Icon { bounds, .. },
                    color,
                    ..
                } => {
                    if color.a <= 0.0 {
                        continue;
                    }
                    (project(bounds), None)
                }
                DrawCmd::GlyphRun { color, .. } => {
                    if color.a <= 0.0 {
                        continue;
                    }
                    if let Some(&(node, bounds, uniform)) = runs.get(&index) {
                        text = Some(node);
                        (
                            bounds,
                            (uniform && !complex_layer).then_some((bounds, color)),
                        )
                    } else {
                        (clip.affected, None)
                    }
                }
                DrawCmd::Sprite { bounds, .. }
                | DrawCmd::ExternalTexture { bounds, .. }
                | DrawCmd::CustomMaterial { bounds, .. }
                | DrawCmd::BackdropBlur { bounds, .. }
                | DrawCmd::RenderSlot { bounds, .. } => (project(bounds), None),
                _ => (clip.affected, None),
            };
            let Some(affected) = bounds.intersection(clip.affected) else {
                continue;
            };
            if let Some(node) = text {
                result
                    .text
                    .entry(node)
                    .or_default()
                    .push(result.paints.len());
            }
            result.paints.push(Paint {
                affected,
                solid: solid.and_then(|(rect, fill)| Some((rect.intersection(clip.solid)?, fill))),
            });
        }
        result
    }

    fn ratio(&self, node: NodeId, uniform: bool) -> Option<f32> {
        if !uniform {
            return None;
        }
        let runs = self.text.get(&node)?;
        runs.iter().try_fold(f32::INFINITY, |minimum, &index| {
            let target = &self.paints[index];
            let (ink, foreground) = target.solid?;
            if !covers(ink, target.affected) {
                return None;
            }
            let mut background = (self.backdrop.a >= 1.0).then_some(self.backdrop);
            for paint in &self.paints[..index] {
                if paint.affected.intersection(ink).is_none() {
                    continue;
                }
                background = match paint.solid.filter(|(rect, _)| covers(*rect, ink)) {
                    Some((_, fill)) if fill.a >= 1.0 => Some(fill),
                    Some((_, fill)) => background.map(|back| over(fill, back)),
                    None => None,
                };
            }
            if self.paints[index + 1..]
                .iter()
                .any(|paint| paint.affected.intersection(ink).is_some())
            {
                return None;
            }
            let background = background?;
            let ratio = contrast_ratio(over(foreground, background), background);
            ratio.is_finite().then_some(minimum.min(ratio))
        })
    }
}

fn clip_rect(rect: Rect, axes: [bool; 2], fallback: Rect) -> Rect {
    Rect::new(
        if axes[0] { rect.x } else { fallback.x },
        if axes[1] { rect.y } else { fallback.y },
        if axes[0] { rect.width } else { fallback.width },
        if axes[1] {
            rect.height
        } else {
            fallback.height
        },
    )
}

fn inset(rect: Rect, [left, right, top, bottom]: [f32; 4]) -> Rect {
    Rect::new(
        rect.x + left,
        rect.y + top,
        (rect.width - left - right).max(0.0),
        (rect.height - top - bottom).max(0.0),
    )
}

fn covers(rect: Rect, sample: Rect) -> bool {
    rect.contains(sample.x, sample.y)
        && rect.contains(sample.x + sample.width, sample.y + sample.height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preceding_sibling_paint_is_composited_and_later_overlap_is_unproven() {
        let node = UiTree::new().spawn(fret_core::NodeKind::Box, Default::default());
        let viewport = Rect::new(0.0, 0.0, 100.0, 100.0);
        let ink = Rect::new(25.0, 25.0, 20.0, 10.0);
        let black = Color::from_srgb8(0, 0, 0, 255);
        let white = Color::from_srgb8(255, 255, 255, 255);
        let mut draw = DrawList::default();
        let sibling = Rect::new(20.0, 20.0, 60.0, 60.0);
        draw.push_quad(viewport, white, Default::default(), 1.0, Default::default());
        draw.push_quad(sibling, black, Default::default(), 1.0, Default::default());
        draw.push(DrawCmd::GlyphRun {
            source: GlyphRunSource::Text { start: 0, count: 1 },
            color: white,
            offset: [0.0, 0.0],
            stroke_width: 0.0,
            tint_color_glyphs: false,
        });
        let capture = |draw: &DrawList| {
            TextContrastPaint::from_commands(
                draw,
                viewport,
                white,
                1.0,
                BTreeMap::from([(2, (node, ink, true))]),
            )
        };
        let ratio = capture(&draw).ratio(node, true).unwrap();
        assert!((ratio - 21.0).abs() < 0.0001, "{ratio}");
        draw.push_quad(sibling, white, Default::default(), 0.5, Default::default());
        assert_eq!(capture(&draw).ratio(node, true), None);
    }
}
