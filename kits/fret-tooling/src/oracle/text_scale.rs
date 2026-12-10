use std::{
    collections::{BTreeMap, HashMap, HashSet},
    iter::successors,
};

use fret_core::{
    NodeId, UiTree,
    layout::Length,
    paint::{PaintCache, TextGlyphRun, extract_public_draw_list, inspect_text_runs},
    semantics::SemanticsRole,
    text::{TextLayoutCache, TextStyle},
};
use fret_render::{
    DrawList, FontResolver, Rect,
    raster::{GlyphRaster, GlyphRasterizer, MAX_MASK_EXTENT},
};

use super::{
    CoverageLimit, Measurements, OracleFinding, OracleStatus, OracleVerdict,
    descenders::DrawCursor,
    interactive::{is_ancestor_of, surface_scroll_viewport},
    presents_public_text, public_key,
};

const GLYPH_COVERAGE_RULE: &str = "text-scale-2x-glyph-coverage";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum PathSegment {
    Key(String, usize),
    Child(usize),
}

type NodePath = Vec<PathSegment>;

#[derive(Debug)]
struct TextSample {
    node: NodeId,
    key: Option<String>,
    bounds: Option<Rect>,
    rem: bool,
    fixed_px: bool,
    ppem: u16,
    presented: bool,
    editor: bool,
    deferred_to_scroll: bool,
    glyphs: GlyphCoverage,
}

#[derive(Debug, Clone, Copy, Default)]
struct GlyphCoverage {
    sampled: usize,
    clipped: usize,
}

#[derive(Debug)]
pub struct TextScaleSample {
    nodes: BTreeMap<NodePath, TextSample>,
    has_glyphs: bool,
    overlaps: BTreeMap<(NodePath, NodePath), (NodeId, Rect)>,
}

impl TextScaleSample {
    /// Samples public glyph ink at the surface's physical DPI.
    /// The original frame is needed for Core to recover text run ownership.
    pub fn capture(
        tree: &UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        draw: &DrawList,
        root_font_size: f32,
        dpi: f32,
    ) -> Self {
        Self::capture_with_authored_font_sizes(tree, root, text, draw, root_font_size, dpi, |_| {
            false
        })
    }

    /// Uses the winning authored font-size declaration to distinguish explicit
    /// pixel sizes from the implicit runtime default when their values coincide.
    pub fn capture_with_authored_font_sizes(
        tree: &UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        draw: &DrawList,
        root_font_size: f32,
        dpi: f32,
        has_authored_font_size: impl Fn(NodeId) -> bool,
    ) -> Self {
        let mut nodes = BTreeMap::new();
        let default_font_size = TextStyle::default().font_size;
        let dpi = tree.surface_mapping(root).map_or(dpi, |map| map.scale());
        let (presented, glyphs) = sample_glyph_ink(tree, root, text, draw, dpi);
        let has_glyphs = !presented.is_empty()
            || (!draw.glyphs().is_empty() && {
                let mut public_draw = DrawList::new();
                extract_public_draw_list(
                    tree,
                    root,
                    text,
                    &mut PaintCache::new(),
                    dpi,
                    &mut public_draw,
                );
                !public_draw.glyphs().is_empty()
            });
        let mut siblings = BTreeMap::<_, Vec<_>>::new();
        for node in tree.node_ids() {
            if tree.interaction_root(node) != root
                || !tree.is_painted(node)
                || tree.is_exiting_subtree(node)
                || !presents_public_text(tree, node)
            {
                continue;
            }
            let Some(bounds) = tree.bounds(node) else {
                continue;
            };
            if std::iter::successors(Some(node), |&ancestor| {
                (!tree.layers().is_layer_root(ancestor))
                    .then(|| tree.parent(ancestor))
                    .flatten()
            })
            .any(|ancestor| {
                tree.style(ancestor)
                    .is_some_and(|style| style.opacity <= 0.0)
            }) {
                continue;
            }
            let lines: Vec<_> = text
                .semantic_lines(tree, node)
                .filter_map(|(_, line)| {
                    (line.width > 0.0 && line.height > 0.0)
                        .then(|| line.translated([bounds.x, bounds.y]))
                })
                .collect();
            if lines.is_empty() {
                continue;
            }
            let Some(path) = node_path(tree, root, node) else {
                continue;
            };
            let font_size = tree.text_style(node).map(|style| style.font_size);
            let rem = matches!(font_size, Some(Length::Rem(size)) if size > 0.0);
            let fixed_px = matches!(font_size, Some(Length::Px(size)) if size > 0.0)
                && (font_size != Some(default_font_size) || has_authored_font_size(node))
                && tree
                    .semantic_node(node)
                    .is_none_or(|semantics| semantics.role != SemanticsRole::Image);
            let size = match font_size {
                Some(Length::Rem(size)) => size * root_font_size,
                Some(Length::Px(size)) => size,
                _ => 0.0,
            };
            let ppem = (size * dpi * 16.0).round() as u16;
            nodes.insert(
                path.clone(),
                TextSample {
                    node,
                    key: public_key(tree, node).map(str::to_owned),
                    bounds: tree.visual_bounds(node),
                    rem,
                    fixed_px,
                    ppem,
                    presented: presented.contains(&(node, ppem)),
                    editor: tree.text_edit(node).is_some(),
                    deferred_to_scroll: rem && off_scrollport(tree, node),
                    glyphs: glyphs.get(&node).copied().unwrap_or_default(),
                },
            );
            if let Some(parent) = tree.parent(node)
                && !tree.layers().is_layer_root(node)
            {
                siblings
                    .entry(parent)
                    .or_default()
                    .push((path, node, rem, lines));
            }
        }
        let mut overlaps = BTreeMap::new();
        for lines in siblings.values_mut() {
            lines.sort_unstable_by(|(a, ..), (b, ..)| a.cmp(b));
            for (index, (first, node, first_rem, first_lines)) in lines.iter().enumerate() {
                for (second, _, second_rem, second_lines) in &lines[index + 1..] {
                    if (*first_rem || *second_rem)
                        && let Some(intersection) = first_lines.iter().find_map(|first| {
                            second_lines.iter().find_map(|second| {
                                first
                                    .intersection(*second)
                                    .filter(|rect| rect.width > 1.0 && rect.height > 1.0)
                            })
                        })
                    {
                        overlaps.insert((first.clone(), second.clone()), (*node, intersection));
                    }
                }
            }
        }
        Self {
            nodes,
            has_glyphs,
            overlaps,
        }
    }
}

fn sample_glyph_ink(
    tree: &UiTree,
    root: NodeId,
    text: &mut TextLayoutCache,
    draw: &DrawList,
    dpi: f32,
) -> (HashSet<(NodeId, u16)>, HashMap<NodeId, GlyphCoverage>) {
    let mut sizes = HashSet::new();
    let mut coverage = HashMap::<NodeId, GlyphCoverage>::new();
    let mut cursor = DrawCursor::default();
    let mut sampled_runs = HashSet::new();
    let mut rasterizer = GlyphRasterizer::default();
    let mut image = Default::default();
    inspect_text_runs(tree, root, text, draw, dpi, |node, run, fonts| {
        let primary = cursor.advance(draw, &run);
        if !presents_public_text(tree, node) || tree.is_exiting_subtree(node) {
            return;
        }
        let planar_raster = run
            .affine()
            .and_then(|affine| GlyphRaster::screen(dpi, affine));
        let raster = planar_raster.unwrap_or(GlyphRaster {
            scale: dpi,
            zoom: 1.0,
            offset: [0.0; 2],
            snap: false,
        });
        let sample = primary
            && planar_raster.is_some()
            && tree.text_edit(node).is_none()
            && matches!(tree.text_style(node).map(|style| style.font_size), Some(Length::Rem(size)) if size > 0.0)
            && sampled_runs.insert(run.glyphs.as_ptr());
        for (index, &glyph) in run.glyphs.iter().enumerate() {
            let size = (node, glyph.key.size_px_q4);
            if !sample && sizes.contains(&size) {
                continue;
            }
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
            if run.reaches_clip(ink) {
                sizes.insert(size);
            }
            if sample
                && run
                    .modulations
                    .is_none_or(|modulations| modulations[index].color_scale[3] > 0.0)
                && let Some(clipped) = glyph_ink_clipped(
                    &run,
                    ink,
                    [
                        image.placement.width as usize,
                        image.placement.height as usize,
                    ],
                    &image.data,
                )
            {
                let glyphs = coverage.entry(node).or_default();
                glyphs.sampled += 1;
                glyphs.clipped += usize::from(clipped);
            }
        }
    });
    (sizes, coverage)
}

fn glyph_ink_clipped(
    run: &TextGlyphRun<'_>,
    ink: Rect,
    [width, height]: [usize; 2],
    mask: &[u8],
) -> Option<bool> {
    let pixels = width.checked_mul(height)?;
    let channels = mask.len().checked_div(pixels)?;
    if !matches!(channels, 1 | 4) || mask.len() != pixels * channels {
        return None;
    }
    let pitch = [ink.width / width as f32, ink.height / height as f32];
    let reaches = |column: usize, row: usize| {
        let x = ink.x + (column as f32 + 0.5) * pitch[0];
        let y = ink.y + (row as f32 + 0.5) * pitch[1];
        run.reaches_clip(Rect::new(x - 0.01, y - 0.01, 0.02, 0.02))
    };
    let mut covered = false;
    let inside = [
        (0, 0),
        (0, height - 1),
        (width - 1, 0),
        (width - 1, height - 1),
    ]
    .into_iter()
    .all(|(column, row)| reaches(column, row));
    for (index, pixel) in mask.chunks_exact(channels).enumerate() {
        if pixel[channels - 1] < 16 {
            continue;
        }
        covered = true;
        if inside {
            return Some(false);
        }
        if !reaches(index % width, index / width) {
            return Some(true);
        }
    }
    covered.then_some(false)
}

fn off_scrollport(tree: &UiTree, node: NodeId) -> bool {
    let Some(bounds) = tree.visual_bounds(node) else {
        return false;
    };
    successors(Some(node), |&ancestor| {
        tree.parent(ancestor)
            .filter(|_| !tree.layers().is_layer_root(ancestor))
    })
    .skip(1)
    .any(|ancestor| {
        let limit = tree.scroll_limit(ancestor);
        limit.iter().any(|range| range.abs() > 0.5)
            && surface_scroll_viewport(tree, ancestor).is_some_and(|clip| {
                [
                    [
                        bounds.x,
                        bounds.x + bounds.width,
                        clip.x,
                        clip.x + clip.width,
                    ],
                    [
                        bounds.y,
                        bounds.y + bounds.height,
                        clip.y,
                        clip.y + clip.height,
                    ],
                ]
                .into_iter()
                .zip(limit)
                .any(|([start, end, near, far], range)| {
                    range.abs() > 0.5 && (start < near - 0.5 || end > far + 0.5)
                })
            })
    })
}

fn node_path(tree: &UiTree, root: NodeId, mut node: NodeId) -> Option<NodePath> {
    let mut path = Vec::new();
    while node != root {
        let parent = tree.parent(node)?;
        let siblings = tree.children(parent);
        let index = siblings.iter().position(|&child| child == node)?;
        path.push(if let Some(key) = public_key(tree, node) {
            let occurrence = siblings[..index]
                .iter()
                .filter(|&&child| public_key(tree, child) == Some(key))
                .count();
            PathSegment::Key(key.into(), occurrence)
        } else {
            PathSegment::Child(index)
        });
        node = parent;
    }
    path.reverse();
    Some(path)
}

/// Compares independently presented 1× and 2× fixtures at the same viewport
/// and DPI. Keeps the paired scale finding for size, overlap and layout checks,
/// and reports a glyph-specific finding when coverage is the failing check.
pub fn inspect_text_scale(
    baseline: &TextScaleSample,
    scaled: &TextScaleSample,
    layout_failures: usize,
) -> OracleFinding {
    use OracleVerdict::*;
    let mut observed = Vec::new();
    let mut expected_sizes = 0;
    let mut missing = None;
    for (path, before) in baseline
        .nodes
        .iter()
        .filter(|(_, sample)| sample.rem && sample.presented)
    {
        expected_sizes += 1;
        let matched = scaled.nodes.get(path).filter(|after| {
            after.presented
                && after.ppem > before.ppem
                && before
                    .ppem
                    .checked_mul(2)
                    .is_some_and(|expected| after.ppem.abs_diff(expected) <= 1)
        });
        if let Some(after) = matched {
            observed.push([f32::from(before.ppem) / 16.0, f32::from(after.ppem) / 16.0]);
        } else {
            missing.get_or_insert(before);
        }
    }
    let new_overlap = scaled
        .overlaps
        .iter()
        .find(|(pair, _)| !baseline.overlaps.contains_key(pair));
    let fixed = baseline
        .nodes
        .values()
        .find(|sample| sample.fixed_px && sample.presented);
    if fixed.is_none()
        && missing.is_none()
        && new_overlap.is_none()
        && layout_failures == 0
        && expected_sizes > 0
    {
        let coverage = inspect_text_scale_glyph_coverage(baseline, scaled);
        if coverage.verdict == Fail {
            return coverage;
        }
    }
    let (verdict, message, limit) = if !baseline.has_glyphs && !scaled.has_glyphs {
        (
            NeedsReview,
            "The fixture did not present any glyphs at either scale",
            None,
        )
    } else if fixed.is_some() {
        (
            Fail,
            "A visible 1× text node uses a fixed pixel font size",
            Some(CoverageLimit::NonScalablePxFonts),
        )
    } else if expected_sizes == 0 {
        (
            Fail,
            "Rendered text has no measurable rem fonts at 1×",
            Some(CoverageLimit::NonScalablePxFonts),
        )
    } else if missing.is_some() {
        (
            Fail,
            "A visible 1× rem text node disappeared or failed to double its rendered glyph size",
            None,
        )
    } else if new_overlap.is_some() {
        (
            Fail,
            "Shaped sibling text overlaps at 2× where it did not at 1×",
            None,
        )
    } else if layout_failures > 0 {
        (
            Fail,
            "The 2× surface has blocking layout or clipping findings",
            None,
        )
    } else {
        (
            Pass,
            "Presented rem glyphs double without introducing sibling text overlap",
            None,
        )
    };
    let mut finding = OracleFinding::new(
        "text-scale-2x",
        verdict,
        OracleStatus::Enforced,
        message,
        Measurements::TextScalePair {
            physical_ppem: observed,
            expected_sizes,
            new_overlap: new_overlap.map(|(_, (_, bounds))| *bounds),
            layout_failures,
        },
    );
    finding.coverage_limit = limit;
    let text_node = fixed.or(missing);
    finding.node_id = text_node
        .map(|sample| sample.node)
        .or_else(|| new_overlap.map(|(_, (node, _))| *node));
    finding.node_key = text_node.and_then(|sample| sample.key.clone());
    finding.visual_bounds = fixed.and_then(|sample| sample.bounds);
    finding
}

/// Compares clipped raster ink in the supplied 1× and 2× frames, independently
/// of wrapping and line positions. Scrollable text sampled outside its scrollport
/// is checked separately after the caller reveals the item.
pub fn inspect_text_scale_glyph_coverage(
    baseline: &TextScaleSample,
    scaled: &TextScaleSample,
) -> OracleFinding {
    let mut total = GlyphCoverage::default();
    let mut baseline_clipped = 0;
    for (path, before) in &baseline.nodes {
        if !before.rem || before.editor || before.deferred_to_scroll || before.glyphs.sampled == 0 {
            continue;
        }
        let Some(after) = scaled
            .nodes
            .get(path)
            .filter(|after| !after.deferred_to_scroll)
        else {
            continue;
        };
        if after.glyphs.clipped > before.glyphs.clipped {
            return glyph_coverage_finding(after.glyphs, Some(before.glyphs.clipped), Some(after));
        }
        total.sampled += after.glyphs.sampled;
        total.clipped += after.glyphs.clipped;
        baseline_clipped += before.glyphs.clipped;
    }
    glyph_coverage_finding(total, Some(baseline_clipped), None)
}

/// Checks the last item's scalable glyphs in a settled 2× frame captured after
/// tail navigation. Use the same tree and frame for the hit and focus checks.
pub fn inspect_text_scale_overlay_tail_glyphs(
    tree: &UiTree,
    scaled: &TextScaleSample,
    last_item: NodeId,
) -> OracleFinding {
    let mut total = GlyphCoverage::default();
    for sample in scaled.nodes.values().filter(|sample| {
        sample.rem
            && !sample.editor
            && (sample.node == last_item || is_ancestor_of(tree, last_item, sample.node))
    }) {
        if sample.glyphs.clipped > 0 {
            return glyph_coverage_finding(sample.glyphs, None, Some(sample));
        }
        if sample.glyphs.sampled == 0 {
            return glyph_coverage_finding(sample.glyphs, None, None)
                .at(tree, sample.node)
                .limited(CoverageLimit::SurfaceUnavailable);
        }
        total.sampled += sample.glyphs.sampled;
    }
    glyph_coverage_finding(total, None, None).at(tree, last_item)
}

fn glyph_coverage_finding(
    glyphs: GlyphCoverage,
    baseline_clipped: Option<usize>,
    node: Option<&TextSample>,
) -> OracleFinding {
    let (verdict, message) = if node.is_some() {
        (
            OracleVerdict::Fail,
            "Clipping loses retained glyph ink at 2× text scale",
        )
    } else if glyphs.sampled == 0 {
        (
            OracleVerdict::NeedsReview,
            "The fixture has no comparable scalable glyph ink",
        )
    } else {
        (
            OracleVerdict::Pass,
            "The sampled glyphs retain their ink coverage at 2× text scale",
        )
    };
    let mut finding = OracleFinding::new(
        GLYPH_COVERAGE_RULE,
        verdict,
        if verdict == OracleVerdict::NeedsReview {
            OracleStatus::Measured
        } else {
            OracleStatus::Enforced
        },
        message,
        Measurements::GlyphCoverage {
            sampled_glyphs: glyphs.sampled,
            clipped_glyphs: glyphs.clipped,
            baseline_clipped_glyphs: baseline_clipped,
        },
    );
    if let Some(sample) = node {
        finding.node_id = Some(sample.node);
        finding.node_key = sample.key.clone();
        finding.visual_bounds = sample.bounds;
    }
    finding
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emitted_glyphs_must_grow_even_if_the_fixture_claims_to_be_scaled() {
        let sample = |ppem| TextScaleSample {
            nodes: BTreeMap::from([(
                vec![],
                TextSample {
                    node: NodeId::default(),
                    key: None,
                    bounds: None,
                    rem: true,
                    fixed_px: false,
                    ppem,
                    presented: true,
                    editor: false,
                    deferred_to_scroll: false,
                    glyphs: GlyphCoverage::default(),
                },
            )]),
            has_glyphs: true,
            overlaps: BTreeMap::new(),
        };
        let baseline = sample(192);
        assert_eq!(
            inspect_text_scale(&baseline, &sample(192), 0).verdict,
            OracleVerdict::Fail
        );
        assert_eq!(
            inspect_text_scale(&baseline, &sample(384), 0).verdict,
            OracleVerdict::Pass
        );
        assert_eq!(
            inspect_text_scale(&baseline, &sample(384), 1).verdict,
            OracleVerdict::Fail
        );
    }
}
