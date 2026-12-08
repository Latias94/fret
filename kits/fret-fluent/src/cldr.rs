//! Compact, static CLDR formatting patterns for the locales enabled at build time.

mod calendar;
mod data;

pub use calendar::CalendarData;
pub use intl_pluralrules::PluralCategory;

#[derive(Debug)]
pub struct NumberSymbols {
    pub decimal: &'static str,
    pub group: &'static str,
    pub plus: &'static str,
    pub minus: &'static str,
    /// The digits zero through nine in the locale's default numbering system.
    pub digits: &'static str,
    pub minimum_grouping_digits: u8,
}

/// CLDR two-element and multi-element list patterns with `{0}` and `{1}` placeholders.
#[derive(Debug)]
pub struct ListPatterns {
    pub pair: &'static str,
    pub start: &'static str,
    pub middle: &'static str,
    pub end: &'static str,
}

/// CLDR patterns with `other` as the default for missing plural categories.
#[derive(Debug)]
pub struct PluralPatterns(&'static str);

impl PluralPatterns {
    pub fn get(&self, category: PluralCategory) -> &'static str {
        let index: usize = match category {
            PluralCategory::OTHER => 0,
            PluralCategory::ZERO => 1,
            PluralCategory::ONE => 2,
            PluralCategory::TWO => 3,
            PluralCategory::FEW => 4,
            PluralCategory::MANY => 5,
        };
        let mut patterns = self.0.split('\n');
        let other = patterns.next().unwrap_or_default();
        index
            .checked_sub(1)
            .and_then(|index| patterns.nth(index))
            .filter(|pattern| !pattern.is_empty())
            .unwrap_or(other)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelativeTimeUnit {
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Month,
    Quarter,
    Year,
}

#[derive(Debug)]
pub struct RelativeTimePatterns {
    names: &'static [(i8, &'static str)],
    pub past: PluralPatterns,
    pub future: PluralPatterns,
}

impl RelativeTimePatterns {
    /// Returns a named relative value such as `yesterday` when CLDR supplies one.
    pub fn named(&self, offset: i8) -> Option<&'static str> {
        self.names
            .iter()
            .find_map(|&(key, name)| (key == offset).then_some(name))
    }
}

#[derive(Debug)]
pub struct LocaleData {
    pub locale: &'static str,
    pub numbers: NumberSymbols,
    pub decimal_pattern: &'static str,
    pub default_currency: &'static str,
    /// Standard CLDR currency pattern. `¤` marks the currency symbol.
    pub currency_pattern: &'static str,
    /// Currency pattern for an alphabetic symbol adjacent to the number.
    pub currency_pattern_alpha_next_to_number: &'static str,
    pub and_list: ListPatterns,
    pub or_list: ListPatterns,
    /// Short decimal patterns indexed by base-10 exponent starting at 3.
    pub compact_patterns: &'static [PluralPatterns],
    currencies: &'static str,
    relative: &'static [RelativeTimePatterns; 8],
}

impl LocaleData {
    /// Resolves the case-insensitive primary language, falling back to `en-US`.
    pub fn for_locale(locale: &str) -> &'static Self {
        let language = calendar::language(locale);
        data::LOCALES
            .iter()
            .find(|data| calendar::language(data.locale).eq_ignore_ascii_case(language))
            .unwrap_or(&data::LOCALES[0])
    }

    /// Returns the distinct CLDR symbol for an uppercase currency code.
    /// Use the currency code itself if this returns `None`.
    pub fn currency_symbol(&self, code: &str) -> Option<&'static str> {
        if code.len() != 3 || !code.bytes().all(|byte| byte.is_ascii_uppercase()) {
            return None;
        }
        self.currencies
            .lines()
            .find_map(|entry| entry.strip_prefix(code))
    }

    /// Selects a raw CLDR short decimal pattern by absolute magnitude and plural category.
    /// `0` denotes ordinary decimal formatting. Above the last bucket, use that bucket's scale.
    pub fn compact_pattern(
        &self,
        magnitude: u64,
        category: PluralCategory,
    ) -> Option<&'static str> {
        let index = magnitude.checked_ilog10()?.checked_sub(3)? as usize;
        self.compact_patterns
            .get(index)
            .or_else(|| self.compact_patterns.last())
            .map(|patterns| patterns.get(category))
    }

    pub fn relative_time(&self, unit: RelativeTimeUnit) -> &RelativeTimePatterns {
        &self.relative[unit as usize]
    }

    pub fn calendar(&self) -> &'static CalendarData {
        CalendarData::for_locale(self.locale)
    }
}
