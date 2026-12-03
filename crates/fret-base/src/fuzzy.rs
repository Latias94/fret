use std::ops::Range;

use unicode_segmentation::UnicodeSegmentation;

/// An ordered subsequence match in the original text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FuzzyMatch {
    /// Higher scores prefer compact matches, prefixes, and word starts.
    pub score: i64,
    /// Merged, half-open UTF-8 byte ranges, aligned to grapheme boundaries.
    pub byte_ranges: Vec<Range<usize>>,
    /// The same ranges in zero-based extended grapheme cluster indices.
    pub grapheme_ranges: Vec<Range<usize>>,
}

const MAX_DP_CELLS: usize = 16_384;
const GAP: i64 = 32;

/// Matches query graphemes in order against whole graphemes in `text`.
///
/// Comparison uses Unicode lowercase and preserves accents. Short inputs prefer
/// compact spans. Large inputs use the first ordered subsequence. An empty query
/// matches with score zero and no ranges. Callers choose the order of equal scores.
pub fn fuzzy_match(text: &str, query: &str) -> Option<FuzzyMatch> {
    if query.is_empty() {
        return Some(FuzzyMatch::default());
    }
    let query_len = query.graphemes(true).count();
    let text_len = text.graphemes(true).count();
    if query_len > text_len {
        return None;
    }
    if text_len > MAX_DP_CELLS / query_len {
        let mut result = FuzzyMatch::default();
        let mut previous = None;
        let matched = match_subsequence(text, query, |index, byte, glyph| {
            result.score += match previous {
                Some(prior) => -GAP * narrow(index - prior - 1),
                None if index == 0 => 16,
                None => -narrow(index).min(8),
            };
            previous = Some(index);
            result.push_span(index, byte, glyph);
        });
        result.score += length_score(text_len, query_len);
        return matched.then_some(result);
    }
    let query: Vec<_> = query.graphemes(true).collect();
    let text: Vec<_> = text.grapheme_indices(true).collect();
    let mut previous = vec![None; text.len()];
    let mut scores = previous.clone();
    let mut backtrack = Vec::with_capacity(query.len() - 1);
    for (query_index, needle) in query.iter().enumerate() {
        let mut best_prefix = None;
        let mut parents = Vec::new();
        if query_index > 0 {
            parents.resize(text.len(), 0);
        }
        for (index, &(_, glyph)) in text.iter().enumerate() {
            if let Some(prior) = index.checked_sub(1)
                && let Some(score) = previous[prior]
            {
                let weighted = score + GAP * narrow(prior);
                if best_prefix.is_none_or(|(best, _)| weighted > best) {
                    best_prefix = Some((weighted, prior));
                }
            }
            scores[index] = if !grapheme_eq(glyph, needle) {
                None
            } else if query_index == 0 {
                Some(start_score(&text, index))
            } else {
                best_prefix.map(|(weighted, prior)| {
                    parents[index] = prior;
                    weighted - GAP * narrow(index - 1)
                })
            };
        }
        if query_index > 0 {
            backtrack.push(parents);
        }
        if scores.iter().all(Option::is_none) {
            return None;
        }
        std::mem::swap(&mut previous, &mut scores);
    }
    let (mut end, score) = previous
        .into_iter()
        .enumerate()
        .filter_map(|(index, score)| Some((index, score?)))
        .max_by_key(|&(index, score)| (score, std::cmp::Reverse(index)))?;
    let mut indices = Vec::with_capacity(query.len());
    indices.push(end);
    for parents in backtrack.iter().rev() {
        end = parents[end];
        indices.push(end);
    }
    let mut result = FuzzyMatch {
        score: score + length_score(text_len, query_len),
        ..Default::default()
    };
    for index in indices.into_iter().rev() {
        let (byte, cluster) = text[index];
        result.push_span(index, byte, cluster);
    }
    Some(result)
}

impl FuzzyMatch {
    fn push_span(&mut self, index: usize, byte: usize, cluster: &str) {
        let next_byte = byte + cluster.len();
        if let Some(range) = self.grapheme_ranges.last_mut()
            && range.end == index
        {
            range.end = index + 1;
            if let Some(bytes) = self.byte_ranges.last_mut() {
                bytes.end = next_byte;
            }
        } else {
            self.grapheme_ranges.push(index..index + 1);
            self.byte_ranges.push(byte..next_byte);
        }
    }
}

pub(crate) fn fuzzy_is_match(text: &str, query: &str) -> bool {
    match_subsequence(text, query, |_, _, _| {})
}

fn match_subsequence(text: &str, query: &str, mut matched: impl FnMut(usize, usize, &str)) -> bool {
    let mut text = text.grapheme_indices(true).enumerate();
    query.graphemes(true).all(|needle| {
        let Some((index, (byte, glyph))) = text.find(|&(_, (_, glyph))| grapheme_eq(glyph, needle))
        else {
            return false;
        };
        matched(index, byte, glyph);
        true
    })
}

pub(crate) fn fuzzy_match_aliases(
    text: &str,
    query: &str,
    aliases: &[smol_str::SmolStr],
) -> Option<FuzzyMatch> {
    let label = fuzzy_match(text, query);
    let alias = aliases
        .iter()
        .filter_map(|alias| fuzzy_match(alias, query))
        .map(|matched| matched.score - 8)
        .max();
    match (label, alias) {
        (Some(label), alias) if alias.is_none_or(|score| label.score >= score) => Some(label),
        (_, Some(score)) => Some(FuzzyMatch {
            score,
            ..Default::default()
        }),
        (label, None) => label,
    }
}

fn start_score(text: &[(usize, &str)], index: usize) -> i64 {
    if index == 0 {
        return 16;
    }
    let start = text[index].1.chars().next();
    let previous = text[index - 1].1.chars().next();
    let word_start = previous.is_some_and(|previous| {
        !previous.is_alphanumeric()
            || previous.is_lowercase() && start.is_some_and(char::is_uppercase)
    });
    i64::from(word_start) * 8 - narrow(index).min(8)
}

fn grapheme_eq(left: &str, right: &str) -> bool {
    left == right
        || left
            .chars()
            .flat_map(char::to_lowercase)
            .eq(right.chars().flat_map(char::to_lowercase))
}

fn narrow(value: usize) -> i64 {
    value.min(i32::MAX as usize) as i64
}

fn length_score(text: usize, query: usize) -> i64 {
    narrow(query) * 16 - narrow(text - query).min(16)
}
