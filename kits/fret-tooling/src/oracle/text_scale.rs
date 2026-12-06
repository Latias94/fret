use std::collections::{BTreeMap, HashSet};

use fret_core::{
    NodeId, UiTree,
    layout::Length,
    paint::{PaintCache, extract_public_draw_list, inspect_text_runs},
    text::TextLayoutCache,
};
use fret_render::{
    DrawList, FontResolver, Rect,
    raster::{GlyphRaster, GlyphRasterizer, MAX_MASK_EXTENT},
};

use super::{
    CoverageLimit, Measurements, OracleFinding, OracleStatus, OracleVerdict, presents_public_text,
    public_key,
};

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
    rem: bool,
    ppem: u16,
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
        let mut nodes = BTreeMap::new();
        let dpi = tree.surface_mapping(root).map_or(dpi, |map| map.scale());
        let presented = visible_glyph_sizes(tree, root, text, draw, dpi);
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
                || !tree.eligibility(node).is_painted()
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
            let size = match font_size {
                Some(Length::Rem(size)) => size * root_font_size,
                Some(Length::Px(size)) => size,
                _ => 0.0,
            };
            let ppem = (size * dpi * 16.0).round() as u16;
            if presented.contains(&(node, ppem)) {
                nodes.insert(
                    path.clone(),
                    TextSample {
                        node,
                        key: public_key(tree, node).map(str::to_owned),
                        rem,
                        ppem,
                    },
                );
            }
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

fn visible_glyph_sizes(
    tree: &UiTree,
    root: NodeId,
    text: &mut TextLayoutCache,
    draw: &DrawList,
    dpi: f32,
) -> HashSet<(NodeId, u16)> {
    let mut sizes = HashSet::new();
    let mut rasterizer = GlyphRasterizer::default();
    let mut image = Default::default();
    inspect_text_runs(tree, root, text, draw, dpi, |node, run, fonts| {
        if !presents_public_text(tree, node) || tree.is_exiting_subtree(node) {
            return;
        }
        let raster = run
            .affine()
            .and_then(|affine| GlyphRaster::screen(dpi, affine))
            .unwrap_or(GlyphRaster {
                scale: dpi,
                zoom: 1.0,
                offset: [0.0; 2],
                snap: false,
            });
        for &glyph in run.glyphs {
            let size = (node, glyph.key.size_px_q4);
            if sizes.contains(&size) {
                continue;
            }
            let mut glyph = glyph;
            glyph.x += run.offset[0];
            glyph.y += run.offset[1];
            let bounds = raster
                .placement(glyph, run.stroke_width)
                .and_then(|placement| {
                    let font = fonts.resolve_font(glyph.key.font_id)?;
                    let mut scaled = rasterizer.scale(
                        draw.font_scope(),
                        font,
                        placement.variant,
                        MAX_MASK_EXTENT,
                    )?;
                    let bitmap = scaled.render_into(&mut image)?;
                    Some(placement.bounds(bitmap.bounds))
                });
            if bounds.is_some_and(|bounds| run.reaches_clip(bounds)) {
                sizes.insert(size);
            }
        }
    });
    sizes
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
/// and DPI. The ordinary layout oracle checks the 2× surface for clipping.
pub fn inspect_text_scale(
    baseline: &TextScaleSample,
    scaled: &TextScaleSample,
    layout_failures: usize,
) -> OracleFinding {
    use OracleVerdict::*;
    let mut observed = Vec::new();
    let mut expected_sizes = 0;
    let mut missing = None;
    for (path, before) in baseline.nodes.iter().filter(|(_, sample)| sample.rem) {
        expected_sizes += 1;
        let matched = scaled.nodes.get(path).filter(|after| {
            after.ppem > before.ppem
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
    let (verdict, message, limit) = if !baseline.has_glyphs && !scaled.has_glyphs {
        (
            NeedsReview,
            "The fixture did not present any glyphs at either scale",
            None,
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
    finding.node_id = missing
        .map(|sample| sample.node)
        .or_else(|| new_overlap.map(|(_, (node, _))| *node));
    finding.node_key = missing.and_then(|sample| sample.key.clone());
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
                    rem: true,
                    ppem,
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
