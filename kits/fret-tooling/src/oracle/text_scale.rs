use std::collections::{BTreeMap, BTreeSet, HashMap};

use fret_core::{
    NodeId, UiTree,
    layout::Length,
    paint::{PaintCache, extract_draw_list_unobserved},
    semantics::SemanticsFlags,
    text::TextLayoutCache,
};
use fret_render::{DrawList, Rect};

use super::{CoverageLimit, Measurements, OracleFinding, OracleStatus, OracleVerdict};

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
    overlaps: BTreeMap<(NodeId, NodeId), Rect>,
}

impl TextScaleSample {
    /// Samples the laid-out surface and emitted glyphs at its physical DPI.
    pub fn capture(
        tree: &UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        draw: &DrawList,
        root_font_size: f32,
        dpi: f32,
    ) -> Self {
        let mut nodes = BTreeMap::new();
        let mut presented = HashMap::<_, usize>::new();
        let mut presented_sizes = BTreeSet::new();
        for glyph in draw.glyphs() {
            presented_sizes.insert(glyph.key.size_px_q4);
            *presented.entry(glyph.key).or_default() += 1;
        }
        let mut local_draw = DrawList::new();
        let mut local_paint = PaintCache::new();
        let mut siblings = BTreeMap::<_, Vec<_>>::new();
        for node in tree.node_ids() {
            if tree.interaction_root(node) != root
                || !tree.eligibility(node).is_painted()
                || tree.is_exiting_subtree(node)
                || tree.semantic_flags(node).intersects(
                    SemanticsFlags::SECRET
                        | SemanticsFlags::AGENT_HIDDEN
                        | SemanticsFlags::DEBUG_OVERLAY,
                )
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
            let font_size = tree.text_style(node).map(|style| style.font_size);
            let rem = matches!(font_size, Some(Length::Rem(size)) if size > 0.0);
            let size = match font_size {
                Some(Length::Rem(size)) => size * root_font_size,
                Some(Length::Px(size)) => size,
                _ => 0.0,
            };
            let ppem = (size * dpi * 16.0).round() as u16;
            if ppem > 0 && presented_sizes.contains(&ppem) {
                // Probe this node's laid-out subtree so a same-size glyph on a
                // sibling cannot stand in for a missing or unscaled label.
                extract_draw_list_unobserved(
                    tree,
                    node,
                    text,
                    &mut local_paint,
                    dpi,
                    &mut local_draw,
                );
                if let Some(path) = node_path(tree, root, node)
                    && local_draw.glyphs().iter().any(|glyph| {
                        if glyph.key.size_px_q4 == ppem
                            && let Some(remaining) = presented.get_mut(&glyph.key)
                            && *remaining > 0
                        {
                            *remaining -= 1;
                            return true;
                        }
                        false
                    })
                {
                    nodes.insert(
                        path,
                        TextSample {
                            node,
                            key: super::public_key(tree, node).map(str::to_owned),
                            rem,
                            ppem,
                        },
                    );
                }
            }
            if let Some(parent) = tree.parent(node)
                && !tree.layers().is_layer_root(node)
            {
                siblings.entry(parent).or_default().push((node, rem, lines));
            }
        }
        let mut overlaps = BTreeMap::new();
        for lines in siblings.values_mut() {
            lines.sort_unstable_by_key(|(node, _, _)| *node);
            for (index, (first, first_rem, first_lines)) in lines.iter().enumerate() {
                for (second, second_rem, second_lines) in &lines[index + 1..] {
                    if (*first_rem || *second_rem)
                        && let Some(intersection) = first_lines.iter().find_map(|first| {
                            second_lines.iter().find_map(|second| {
                                first
                                    .intersection(*second)
                                    .filter(|rect| rect.width > 1.0 && rect.height > 1.0)
                            })
                        })
                    {
                        overlaps.insert((*first, *second), intersection);
                    }
                }
            }
        }
        Self {
            nodes,
            has_glyphs: !draw.glyphs().is_empty(),
            overlaps,
        }
    }
}

fn node_path(tree: &UiTree, root: NodeId, mut node: NodeId) -> Option<NodePath> {
    let mut path = Vec::new();
    while node != root {
        let parent = tree.parent(node)?;
        let siblings = tree.children(parent);
        let index = siblings.iter().position(|&child| child == node)?;
        path.push(if let Some(key) = tree.key(node) {
            let occurrence = siblings[..index]
                .iter()
                .filter(|&&child| tree.key(child) == Some(key))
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
            new_overlap: new_overlap.map(|(_, bounds)| *bounds),
            layout_failures,
        },
    );
    finding.coverage_limit = limit;
    finding.node_id = missing
        .map(|sample| sample.node)
        .or_else(|| new_overlap.map(|((node, _), _)| *node));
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
