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

/// Matches query graphemes in order against whole graphemes in `text`.
///
/// Comparison uses Unicode lowercase and preserves accents. The search finds the
/// earliest matching end, then walks backward to compact the match. An empty query
/// matches with score zero and no ranges. Callers choose the order of equal scores.
pub fn fuzzy_match(text: &str, query: &str) -> Option<FuzzyMatch> {
    let query: Vec<_> = query.graphemes(true).collect();
    if query.is_empty() {
        return Some(FuzzyMatch::default());
    }
    let text: Vec<_> = text.grapheme_indices(true).collect();
    if query.len() > text.len() {
        return None;
    }
    let mut forward = text.iter().enumerate();
    let end = query.iter().try_fold(0, |_, needle| {
        forward
            .find(|(_, (_, glyph))| grapheme_eq(glyph, needle))
            .map(|(index, _)| index)
    })?;
    let mut backward = text[..=end].iter().enumerate().rev();
    let mut indices = Vec::with_capacity(query.len());
    for needle in query.iter().rev() {
        let (index, _) = backward.find(|(_, (_, glyph))| grapheme_eq(glyph, needle))?;
        indices.push(index);
    }

    let mut result = FuzzyMatch::default();
    let start = *indices.last()?;
    let gaps = end - start + 1 - query.len();
    result.score = narrow(query.len()) * 16
        - narrow(gaps) * 3
        - narrow(start)
        - narrow(text.len() - query.len())
        + if start == 0 { 16 } else { 0 };
    for index in indices.into_iter().rev() {
        let (byte, cluster) = text[index];
        let prev = index
            .checked_sub(1)
            .and_then(|prev| text[prev].1.chars().next());
        let first = cluster.chars().next();
        if prev.is_none_or(|prev| {
            !prev.is_alphanumeric() || prev.is_lowercase() && first.is_some_and(char::is_uppercase)
        }) {
            result.score += 8;
        }
        let next_byte = byte + cluster.len();
        if let Some(range) = result.grapheme_ranges.last_mut()
            && range.end == index
        {
            range.end = index + 1;
            if let Some(bytes) = result.byte_ranges.last_mut() {
                bytes.end = next_byte;
            }
        } else {
            result.grapheme_ranges.push(index..index + 1);
            result.byte_ranges.push(byte..next_byte);
        }
    }
    Some(result)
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
