use fret_fluent::cldr::{LocaleData, PluralCategory, RelativeTimeUnit};

#[test]
fn fallback_and_number_symbols() {
    let english = LocaleData::for_locale("en-US");
    assert_eq!(english.locale, "en-US");
    assert_eq!(english.numbers.decimal, ".");
    assert_eq!(english.numbers.group, ",");
    assert_eq!(english.currency_symbol("USD"), Some("$"));
    assert_eq!(english.default_currency, "USD");
    assert_eq!(
        english.currency_pattern_alpha_next_to_number,
        "¤\u{a0}#,##0.00"
    );
    assert_eq!(english.calendar().weekdays_full[0], "Monday");
    assert_eq!(english.calendar().first_day_of_week, 6);
    assert!(std::ptr::eq(LocaleData::for_locale("unknown"), english));
    if !cfg!(feature = "locale-fr-fr") {
        assert!(std::ptr::eq(LocaleData::for_locale("fr-FR"), english));
    }
    if !cfg!(feature = "locale-ar-eg") {
        assert!(std::ptr::eq(LocaleData::for_locale("ar-EG"), english));
    }
}

#[test]
fn compact_patterns_preserve_digits_plural_and_locale_scaling() {
    let english = LocaleData::for_locale("en-US");
    for (value, expected) in [(1_000, "0K"), (1_000_000, "0M"), (1_000_000_000, "0B")] {
        assert_eq!(
            english.compact_pattern(value, PluralCategory::OTHER),
            Some(expected)
        );
    }
    assert_eq!(english.compact_pattern(999, PluralCategory::OTHER), None);
    #[cfg(feature = "locale-zh-cn")]
    {
        let chinese = LocaleData::for_locale("ZH_cn");
        assert_eq!(chinese.locale, "zh-CN");
        assert_eq!(
            chinese.compact_pattern(1_000, PluralCategory::OTHER),
            Some("0")
        );
        assert_eq!(
            chinese.compact_pattern(10_000, PluralCategory::OTHER),
            Some("0万")
        );
        assert_eq!(
            chinese.compact_pattern(100_000_000, PluralCategory::OTHER),
            Some("0亿")
        );
    }
    #[cfg(feature = "locale-ja-jp")]
    {
        let japanese = LocaleData::for_locale("ja");
        assert_eq!(
            japanese.compact_pattern(100_000_000, PluralCategory::OTHER),
            Some("0億")
        );
        assert_eq!(japanese.currency_symbol("JPY"), Some("￥"));
    }
    #[cfg(feature = "locale-de-de")]
    {
        let german = LocaleData::for_locale("de-DE");
        assert_eq!(
            german.compact_pattern(1_000, PluralCategory::OTHER),
            Some("0")
        );
        assert_eq!(
            german.compact_pattern(1_000_000, PluralCategory::OTHER),
            Some("0\u{a0}Mio'.'")
        );
        assert_eq!(german.currency_pattern, "#,##0.00\u{a0}¤");
        assert_eq!(german.numbers.decimal, ",");
    }
    #[cfg(feature = "locale-fr-fr")]
    {
        let french = LocaleData::for_locale("fr");
        assert_eq!(french.numbers.group, "\u{202f}");
        assert_eq!(french.currency_symbol("USD"), Some("$US"));
    }
    #[cfg(feature = "locale-es-es")]
    {
        let spanish = LocaleData::for_locale("es-ES");
        assert_eq!(spanish.numbers.minimum_grouping_digits, 2);
        assert_eq!(
            spanish.compact_pattern(1_000_000_000, PluralCategory::OTHER),
            Some("0000\u{a0}M")
        );
    }
}

#[test]
fn list_patterns_and_relative_times_cover_native_grammar() {
    let english = LocaleData::for_locale("en-US");
    assert_eq!(english.and_list.pair, "{0} and {1}");
    assert_eq!(english.and_list.end, "{0}, and {1}");
    assert_eq!(english.or_list.end, "{0}, or {1}");
    let day = english.relative_time(RelativeTimeUnit::Day);
    assert_eq!(day.named(-1), Some("yesterday"));
    assert_eq!(day.named(2), None);
    assert_eq!(day.past.get(PluralCategory::ONE), "{0} day ago");
    assert_eq!(day.future.get(PluralCategory::OTHER), "in {0} days");
    #[cfg(feature = "locale-ar-eg")]
    {
        let arabic = LocaleData::for_locale("ar-EG");
        assert_eq!(arabic.numbers.decimal, "٫");
        assert_eq!(arabic.numbers.group, "٬");
        assert_eq!(arabic.numbers.digits, "٠١٢٣٤٥٦٧٨٩");
        assert_eq!(arabic.currency_symbol("EGP"), Some("ج.م.\u{200f}"));
        assert_eq!(arabic.and_list.pair, "{0} و{1}");
        assert_eq!(arabic.calendar().first_day_of_week, 5);
        assert_eq!(
            arabic.compact_pattern(1_000, PluralCategory::FEW),
            Some("0\u{a0}آلاف")
        );
        let day = arabic.relative_time(RelativeTimeUnit::Day);
        assert_eq!(day.future.get(PluralCategory::TWO), "خلال يومين");
        assert_eq!(day.future.get(PluralCategory::FEW), "خلال {0} أيام");
        assert_eq!(day.named(0), Some("اليوم"));
    }
}
