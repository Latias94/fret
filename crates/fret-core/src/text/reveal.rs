use unicode_segmentation::UnicodeSegmentation;

use crate::UiValue;

/// Determines whether a reveal changes the input to shaping.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VisibleCharsMode {
    /// Keep the full shaping, wrapping, alignment and measurement.
    #[default]
    AfterShaping,
    /// Shape and measure only the visible source prefix.
    BeforeShaping,
}

pub(super) fn visible_chars(value: &UiValue) -> Option<Option<u32>> {
    Some(Some(match value {
        UiValue::I64(value) => u32::try_from(*value).ok()?,
        UiValue::U64(value) => u32::try_from(*value).ok()?,
        UiValue::F64(value)
            if (0.0..=f64::from(u32::MAX)).contains(value) && value.fract() == 0.0 =>
        {
            *value as u32
        }
        _ => return None,
    }))
}

/// Counts extended Unicode grapheme clusters using the same boundary rule as `visible-chars`.
pub fn reveal_grapheme_count(text: &str) -> usize {
    text.graphemes(true).count()
}

/// Returns the first extended Unicode grapheme cluster of `text`, if any.
pub fn next_reveal_grapheme(text: &str) -> Option<&str> {
    text.graphemes(true).next()
}

/// Returns the `index`-th extended Unicode grapheme cluster of `text`, if any.
pub fn reveal_grapheme_at(text: &str, index: usize) -> Option<&str> {
    text.graphemes(true).nth(index)
}

pub(super) fn byte_limit(text: &str, chars: Option<u32>, ratio: Option<f32>) -> Option<usize> {
    let mut count = chars.map_or(usize::MAX, |count| count as usize);
    if let Some(ratio) = ratio.filter(|ratio| ratio.is_finite() && *ratio < 1.0) {
        count = count.min((text.graphemes(true).count() as f32 * ratio.max(0.0)).round() as usize);
    }
    if count == usize::MAX {
        return None;
    }
    text.grapheme_indices(true).nth(count).map(|(byte, _)| byte)
}
