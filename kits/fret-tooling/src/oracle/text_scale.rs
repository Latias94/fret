use std::collections::{BTreeMap, BTreeSet};

use fret_core::{NodeId, UiTree, layout::Length, semantics::SemanticsFlags, text::TextLayoutCache};
use fret_render::{DrawList, Rect};

use super::{CoverageLimit, Measurements, OracleFinding, OracleStatus, OracleVerdict};

#[derive(Debug)]
pub struct TextScaleSample {
    rem_sizes: BTreeSet<u16>,
    glyphs: BTreeMap<u16, BTreeMap<u16, usize>>,
    overlaps: BTreeMap<(NodeId, NodeId), Rect>,
}

impl TextScaleSample {
    /// Samples the laid-out surface and its actual presented glyphs. Font IDs
    /// are cache-local, so the comparison uses glyph IDs within each size bin.
    pub fn capture(
        tree: &UiTree,
        root: NodeId,
        text: &mut TextLayoutCache,
        draw: &DrawList,
        root_font_size: f32,
        dpi: f32,
    ) -> Self {
        let mut rem_sizes = BTreeSet::new();
        let mut glyphs = BTreeMap::<_, BTreeMap<_, _>>::new();
        for glyph in draw.glyphs() {
            *glyphs
                .entry(glyph.key.size_px_q4)
                .or_default()
                .entry(glyph.key.glyph_id)
                .or_default() += 1;
        }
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
            let rem = tree
                .text_style(node)
                .and_then(|style| match style.font_size {
                    Length::Rem(size) if size > 0.0 => Some(size),
                    _ => None,
                });
            if let Some(rem) = rem {
                rem_sizes.insert((rem * root_font_size * dpi * 16.0).round() as u16);
            }
            if let Some(parent) = tree.parent(node)
                && !tree.layers().is_layer_root(node)
            {
                siblings
                    .entry(parent)
                    .or_default()
                    .push((node, rem.is_some(), lines));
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
            rem_sizes,
            glyphs,
            overlaps,
        }
    }
}

/// Compares independently presented 1× and 2× fixtures at the same viewport
/// and DPI. The ordinary layout oracle checks the 2× surface for clipping.
pub fn inspect_text_scale(
    baseline: &TextScaleSample,
    scaled: &TextScaleSample,
    layout_failures: usize,
) -> OracleFinding {
    use OracleVerdict::*;
    // A fixed-size label can supply the same glyph at the expected size
    // in both frames. Require a change in the emitted size distribution.
    let sizes_changed = baseline.glyphs != scaled.glyphs;
    let observed: Vec<_> = baseline
        .rem_sizes
        .iter()
        .filter(|_| sizes_changed)
        .filter_map(|&before| {
            let glyphs = baseline.glyphs.get(&before)?;
            let expected = before.checked_mul(2)?;
            ((expected.saturating_sub(1))..=(expected.saturating_add(1)))
                .filter(|&after| after > before)
                .find(|after| {
                    scaled
                        .glyphs
                        .get(after)
                        .is_some_and(|scaled| glyphs.keys().any(|glyph| scaled.contains_key(glyph)))
                })
                .map(|after| [f32::from(before) / 16.0, f32::from(after) / 16.0])
        })
        .collect();
    let new_overlap = scaled
        .overlaps
        .iter()
        .find(|(pair, _)| !baseline.overlaps.contains_key(pair));
    let (verdict, message, limit) = if baseline.glyphs.is_empty() && scaled.glyphs.is_empty() {
        (
            NeedsReview,
            "The fixture did not present any glyphs at either scale",
            None,
        )
    } else if baseline.rem_sizes.is_empty() {
        (
            Fail,
            "Rendered text has no measurable rem fonts at 1×",
            Some(CoverageLimit::NonScalablePxFonts),
        )
    } else if observed.len() != baseline.rem_sizes.len() {
        (
            Fail,
            "Not every sampled rem size doubled in the presented glyph stream",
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
            expected_sizes: baseline.rem_sizes.len(),
            new_overlap: new_overlap.map(|(_, bounds)| *bounds),
            layout_failures,
        },
    );
    finding.coverage_limit = limit;
    finding.node_id = new_overlap.map(|((node, _), _)| *node);
    finding
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emitted_glyphs_must_grow_even_if_the_fixture_claims_to_be_scaled() {
        let sample = |size| TextScaleSample {
            rem_sizes: BTreeSet::from([192]),
            glyphs: BTreeMap::from([(size, BTreeMap::from([(7, 1)]))]),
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

        let mut mixed = baseline;
        mixed.glyphs.insert(384, BTreeMap::from([(7, 1)]));
        assert_eq!(
            inspect_text_scale(&mixed, &mixed, 0).verdict,
            OracleVerdict::Fail
        );
    }
}
