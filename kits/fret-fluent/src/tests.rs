use std::sync::{Arc, Mutex};

use fluent_bundle::{
    FluentArgs, FluentResource, FluentValue, concurrent::FluentBundle, memoizer::MemoizerKind,
};
use fret_core::Direction;
use fret_data::{UiValue, i18n::Localizer};

use super::{
    CatalogError, FluentCatalog, FluentInteger, FluentLocalizer, FluentUnsignedInteger,
    FormatError, Message,
};

const COMMON: &str = r#"
ready = Ready
greeting = Hello, { $name }! { "\u2665" }
    .details = { { $name } } / { $number } / { $on } / { -2.50 }
status = { $on ->
    [true] On
   *[false] Off
}
count = { $number ->
    [0] None
    [one] One
    [two] Two
    [few] { $number } few
    [many] Many
   *[other] { $number } other
}
ordered = { $number ->
    [one] Category
    [1] Exact
   *[other] Default
}
precision = { $number ->
    [1.0] Decimal key
    [1] Integer key
   *[other] Default
}
"#;

fn catalog(locale: &str, source: &str) -> FluentCatalog {
    FluentCatalog::new(locale, [source]).unwrap()
}

fn message(key: &str) -> Message<'_> {
    Message {
        key,
        ..Default::default()
    }
}

fn write<'a>(
    localizer: &'a FluentLocalizer,
    message: Message<'_>,
    args: &[(&str, UiValue)],
    out: &mut String,
) -> Result<(), FormatError<'a>> {
    localizer.try_format_message(
        message,
        || args.iter().map(|(key, value)| (*key, value)),
        out,
    )
}

fn render(localizer: &FluentLocalizer, message: Message<'_>, args: &[(&str, UiValue)]) -> String {
    let mut out = String::new();
    write(localizer, message, args, &mut out).unwrap();
    out
}

#[test]
fn domains_group_catalogs_and_pass_context_and_count_to_both_resolvers() {
    let primary = r#"
items = { $context ->
    [toolbar] { $count ->
        [9007199254740993] Exact count
        [one] One item
       *[other] { $count } items
    }
   *[other] All items
}
"#;
    let fallback = r#"
items =
    .short = { detail }
detail = { $context } / { $count }
"#;
    let mut localizer = FluentLocalizer::new(catalog(
        "fr",
        "items = Default domain\n    .short = Default attribute\ndefault-only = Default pattern",
    ));
    let mut primary = catalog("fr", primary);
    primary.set_use_isolating(false);
    let mut fallback = FluentCatalog::with_full_resolver("en", [fallback]).unwrap();
    fallback.set_use_isolating(false);
    assert_eq!(localizer.revision(), 0);
    localizer.set_domain("inventory", primary, [fallback]);
    assert_eq!(localizer.revision(), 1);
    assert_eq!(localizer.locale(), "fr");

    let mut out = String::with_capacity(64);
    for (number, expected) in [
        (UiValue::I64(9_007_199_254_740_993), "Exact count"),
        (UiValue::I64(1), "One item"),
        (UiValue::F64(1.25), "One item"),
        (UiValue::F64(2.25), "2.25 items"),
    ] {
        out.clear();
        let request = Message {
            domain: Some("inventory"),
            ..message("items")
        };
        let args = [("context", UiValue::from("toolbar")), ("count", number)];
        let allocations = allocation_counter::measure(|| {
            write(&localizer, request, &args, &mut out).unwrap();
        });
        assert_eq!(allocations.count_total, 0);
        assert_eq!(out, expected);
    }
    assert_eq!(render(&localizer, message("items"), &[]), "Default domain");
    assert_eq!(
        render(
            &localizer,
            Message {
                domain: Some("inventory"),
                context: Some("other"),
                plural: Some(&UiValue::I64(2)),
                ..message("items")
            },
            &[],
        ),
        "All items"
    );
    assert_eq!(
        render(
            &localizer,
            Message {
                domain: Some("inventory"),
                attr: Some("short"),
                context: Some("toolbar"),
                plural: Some(&UiValue::I64(2)),
                ..message("items")
            },
            &[("count", UiValue::I64(1))],
        ),
        "toolbar / 2"
    );
    for (key, domain) in [("items", "unknown"), ("default-only", "inventory")] {
        out.clear();
        assert!(matches!(
            write(
                &localizer,
                Message {
                    domain: Some(domain),
                    ..message(key)
                },
                &[],
                &mut out,
            ),
            Err(FormatError::MissingPattern)
        ));
        assert!(out.is_empty());
    }
}

#[test]
fn compiled_patterns_match_fluent_bundle() {
    for locale in ["en-GB", "ar", "pl-PL", "pt-PT", "pt-BR"] {
        let localizer = FluentLocalizer::new(catalog(locale, COMMON));
        let mut reference = FluentBundle::new_concurrent(vec![locale.parse().unwrap()]);
        reference
            .add_resource(FluentResource::try_new(COMMON.into()).unwrap())
            .unwrap();
        for number in [
            0.0,
            -0.0,
            1.0,
            2.0,
            4.0,
            12.0,
            -1.0,
            1.25,
            0.5,
            f64::from_bits(1),
        ] {
            let values = [
                ("name", UiValue::from("أمل")),
                ("on", UiValue::Bool(true)),
                ("number", UiValue::F64(number)),
            ];
            let args = FluentArgs::from_iter([
                ("name", FluentValue::from("أمل")),
                ("on", FluentValue::from("true")),
                ("number", FluentValue::from(number)),
            ]);
            for (key, attr) in [
                ("ready", None),
                ("greeting", None),
                ("greeting", Some("details")),
                ("status", None),
                ("count", None),
                ("ordered", None),
                ("precision", None),
            ] {
                let reference_message = reference.get_message(key).unwrap();
                let pattern = match attr {
                    Some(attr) => reference_message.get_attribute(attr).unwrap().value(),
                    None => reference_message.value().unwrap(),
                };
                let mut expected = String::new();
                let mut errors = Vec::new();
                reference
                    .write_pattern(&mut expected, pattern, Some(&args), &mut errors)
                    .unwrap();
                assert!(errors.is_empty(), "{errors:?}");
                assert_eq!(
                    render(
                        &localizer,
                        Message {
                            attr,
                            ..message(key)
                        },
                        &values
                    ),
                    expected,
                    "{locale} {key} {number}"
                );
            }
        }
    }
}

#[test]
fn changing_variables_and_plural_categories_allocate_zero_with_reserved_output() {
    let localizer = FluentLocalizer::new(catalog("pl-PL", COMMON));
    let mut out = String::with_capacity(128);
    for index in 0..80 {
        let name = format!("user {index}");
        let enabled = index % 2 == 0;
        let (number, display, plural) = match index % 7 {
            0 => (UiValue::I64(0), "0".into(), "None".into()),
            1 => (UiValue::I64(1), "1".into(), "One".into()),
            2 => (UiValue::I64(2), "2".into(), "\u{2068}2\u{2069} few".into()),
            3 => (UiValue::I64(-12), "-12".into(), "Many".into()),
            4 => (
                UiValue::I64(i64::MIN),
                "-9223372036854775808".into(),
                "Many".into(),
            ),
            5 => (
                UiValue::I64(i64::MAX),
                "9223372036854775807".into(),
                "Many".into(),
            ),
            _ => {
                let number = f64::from(index) + 0.25;
                (
                    UiValue::F64(number),
                    number.to_string(),
                    format!("\u{2068}{number}\u{2069} other"),
                )
            }
        };
        let values = [
            ("name", UiValue::from(name.as_str())),
            ("number", number),
            ("on", UiValue::Bool(enabled)),
        ];
        let expected = format!(
            "\u{2068}{name}\u{2069} / \u{2068}{display}\u{2069} / \u{2068}{enabled}\u{2069} / \u{2068}-2.50\u{2069}"
        );
        for (key, attr, expected) in [
            ("greeting", Some("details"), expected.as_str()),
            ("count", None, plural.as_str()),
        ] {
            out.clear();
            let allocations = allocation_counter::measure(|| {
                write(
                    &localizer,
                    Message {
                        attr,
                        ..message(key)
                    },
                    &values,
                    &mut out,
                )
                .unwrap();
            });
            assert_eq!(allocations.count_total, 0, "{key}");
            assert_eq!(allocations.bytes_total, 0, "{key}");
            assert_eq!(out, expected);
        }
    }
}

#[test]
fn integer_selects_keep_adjacent_keys_and_plural_operands_distinct() {
    let localizer = FluentLocalizer::new(catalog(
        "ru",
        r#"
choice = { $number ->
    [9007199254740992] Even
    [9007199254740993] Odd
    [one] One
   *[other] Other
}
"#,
    ));
    for (number, expected) in [
        (UiValue::I64(9_007_199_254_740_992), "Even"),
        (UiValue::I64(9_007_199_254_740_993), "Odd"),
        (UiValue::U64(9_007_199_254_740_993), "Odd"),
        (UiValue::F64(9_007_199_254_740_992.0), "Even"),
        (UiValue::I64(9_007_199_254_741_001), "One"),
    ] {
        assert_eq!(
            render(&localizer, message("choice"), &[("number", number)]),
            expected
        );
    }
}

#[test]
fn huge_floats_preserve_cardinal_residues_without_allocating() {
    let localizer = FluentLocalizer::new(catalog(
        "br",
        r#"
count = { $number ->
    [many] Multiple of a million
   *[other] Other
}
"#,
    ));
    let mut out = String::with_capacity(64);
    for (number, expected) in [
        (1e20_f64, "Multiple of a million"),
        (-1e20, "Multiple of a million"),
        (f64::from_bits(1e20_f64.to_bits() + 1), "Other"),
        (u64::MAX as f64, "Other"),
        (f64::MAX, "Other"),
    ] {
        out.clear();
        let args = [("number", UiValue::F64(number))];
        let allocations = allocation_counter::measure(|| {
            write(&localizer, message("count"), &args, &mut out).unwrap();
        });
        assert_eq!(allocations.count_total, 0);
        assert_eq!(out, expected);
    }
}

#[test]
fn bundle_formats_references_functions_and_ordinals() {
    assert!(matches!(
        FluentCatalog::new("en", ["label = { ECHO($name) }"]),
        Err(CatalogError::UnsupportedPattern { key, index: 0 }) if key == "label"
    ));
    let mut catalog = FluentCatalog::with_full_resolver(
        "en",
        [
            "-brand = Fret\ncaption = Widgets",
            r#"
label = { -brand } { caption } { NUMBER($number, minimumFractionDigits: 2) }
rank = { NUMBER($number, type: "ordinal") ->
    [one] First
    [two] Second
    [few] Third
   *[other] Other
}
host = { ECHO($name) }
"#,
        ],
    )
    .unwrap();
    catalog
        .add_function("ECHO", |positional, _| {
            positional.first().cloned().unwrap_or(FluentValue::Error)
        })
        .unwrap();
    let localizer = FluentLocalizer::new(catalog);
    for (key, args, expected) in [
        (
            "label",
            [("number", UiValue::I64(22))],
            "Fret Widgets \u{2068}22.00\u{2069}",
        ),
        ("rank", [("number", UiValue::I64(22))], "Second"),
        ("host", [("name", UiValue::from("Ada"))], "Ada"),
    ] {
        assert_eq!(render(&localizer, message(key), &args), expected);
    }
    assert_eq!(
        render(
            &localizer,
            message("label"),
            &[("number", UiValue::I64(i64::MAX))],
        ),
        "Fret Widgets \u{2068}9223372036854775807.00\u{2069}"
    );
}

#[test]
fn compiled_number_formats_and_selects_wide_integers_without_allocating() {
    let localizer = FluentLocalizer::new(catalog(
        "en",
        r#"
rank = { NUMBER($number, type: "ordinal") ->
    [few] { NUMBER($number, minimumFractionDigits: 2) }rd
   *[other] other
}
"#,
    ));
    let mut out = String::with_capacity(64);
    let args = [("number", UiValue::I64(9_007_199_254_741_023))];
    let allocations = allocation_counter::measure(|| {
        write(&localizer, message("rank"), &args, &mut out).unwrap();
    });
    assert_eq!(allocations.count_total, 0);
    assert_eq!(out, "\u{2068}9007199254741023.00\u{2069}rd");
}

#[test]
fn number_fraction_digit_options_reject_values_outside_the_catalog_budget() {
    for option in ["minimumFractionDigits", "maximumFractionDigits"] {
        for invalid in ["21", "99999999999999999999999999", "-1", "1.5", "\"20\""] {
            let source = format!("value = {{ NUMBER($number, {option}: {invalid}) }}");
            assert!(
                FluentCatalog::new("en", [source.as_str()]).is_err(),
                "{source}"
            );
            let mut full = FluentCatalog::with_full_resolver("en", ["value = Keep"]).unwrap();
            let nested =
                format!("-term = {{ NUMBER(1, {option}: {invalid}) }}\nvalue = {{ -term }}");
            assert!(full.add_resource_overriding(nested).is_err(), "{source}");
            assert_eq!(
                render(&FluentLocalizer::new(full), message("value"), &[]),
                "Keep"
            );
        }
    }
    let localizer = FluentLocalizer::new(catalog(
        "en",
        "value = { NUMBER($number, minimumFractionDigits: 20, maximumFractionDigits: 20) }",
    ));
    assert_eq!(
        render(&localizer, message("value"), &[("number", UiValue::I64(1))]),
        "1.00000000000000000000",
    );
}

#[test]
fn host_supplied_fraction_digits_are_bounded_in_both_formatting_paths() {
    use fluent_bundle::types::{FluentNumber, FluentNumberOptions, FluentType};
    use intl_memoizer::concurrent::IntlLangMemoizer;

    let memoizer = IntlLangMemoizer::new("en".parse().unwrap());
    for (digits, padded) in [(19, 19), (20, 20), (21, 20), (1000, 20), (usize::MAX, 20)] {
        let options = FluentNumberOptions {
            minimum_fraction_digits: Some(digits),
            maximum_fraction_digits: Some(digits),
            ..Default::default()
        };
        let expected = "0".repeat(padded);
        assert_eq!(
            FluentInteger {
                value: i64::MIN,
                options: options.clone()
            }
            .as_string_threadsafe(&memoizer),
            format!("{}.{expected}", i64::MIN),
        );
        assert_eq!(
            FluentUnsignedInteger {
                value: u64::MAX,
                options: options.clone()
            }
            .as_string_threadsafe(&memoizer),
            format!("{}.{expected}", u64::MAX),
        );

        let mut full =
            FluentCatalog::with_full_resolver("en", ["value = { NUMBER(HOST()) }"]).unwrap();
        full.add_function("HOST", move |_, _| {
            FluentNumber::new(1.0, options.clone()).into()
        })
        .unwrap();
        fn formatter<M: MemoizerKind>(value: &FluentValue<'_>, _: &M) -> Option<String> {
            let FluentValue::Number(number) = value else {
                return None;
            };
            assert!(number.options.maximum_fraction_digits.unwrap() <= 20);
            None
        }
        full.set_formatter(Some(formatter));
        assert_eq!(
            render(&FluentLocalizer::new(full), message("value"), &[]),
            format!("1.{expected}"),
        );
    }
}

#[test]
fn formatter_and_isolating_apply_to_both_paths() {
    fn formatter<M: MemoizerKind>(value: &FluentValue<'_>, _: &M) -> Option<String> {
        match value {
            FluentValue::Number(number) => Some(format!("[{}]", number.as_string())),
            FluentValue::Custom(value) => {
                let integer = value.as_ref().as_any().downcast_ref::<FluentInteger>()?;
                Some(format!("[{}]", integer.value))
            }
            _ => None,
        }
    }

    for (isolate, custom) in [(true, true), (false, true), (false, false)] {
        let mut catalog = FluentCatalog::with_full_resolver(
            "en",
            ["-brand = Fret\nfast = Fret: { $number }!\nfull = { -brand }: { $number }!"],
        )
        .unwrap();
        catalog.set_use_isolating(isolate);
        catalog.set_formatter(Some(formatter));
        if !custom {
            catalog.set_formatter(None);
        }
        let localizer = FluentLocalizer::new(catalog);
        for key in ["fast", "full"] {
            for (number, display) in [(42, "42"), (i64::MAX, "9223372036854775807")] {
                let formatted = if custom {
                    format!("[{display}]")
                } else {
                    display.into()
                };
                let value = if isolate {
                    format!("\u{2068}{formatted}\u{2069}")
                } else {
                    formatted
                };
                let expected = format!("Fret: {value}!");
                assert_eq!(
                    render(
                        &localizer,
                        message(key),
                        &[("number", UiValue::I64(number))]
                    ),
                    expected,
                );
            }
        }
    }
}

#[test]
fn overrides_replace_fast_and_full_entries_in_order_including_attributes() {
    let mut localizer = FluentLocalizer::new(
        FluentCatalog::with_full_resolver(
            "en",
            ["title = Old\n    .label = Cached\n    .gone = Old attribute\nkept = Unrelated\n-brand = Original"],
        )
        .unwrap(),
    );
    localizer.set_fallbacks([catalog(
        "en",
        "title = Fallback\n    .label = Fallback attribute\n    .gone = Fallback gone",
    )]);
    let check = |localizer: &FluentLocalizer, attr, expected: &str| {
        assert_eq!(
            render(
                localizer,
                Message {
                    attr,
                    ..message("title")
                },
                &[]
            ),
            expected
        );
    };
    check(&localizer, None, "Old");
    check(&localizer, Some("label"), "Cached");
    localizer
        .add_resource_overriding(
            "-brand = Replacement\ntitle = { -brand }\n    .label = { -brand }",
        )
        .unwrap();
    check(&localizer, None, "Replacement");
    check(&localizer, Some("label"), "Replacement");
    check(&localizer, Some("gone"), "Fallback gone");
    assert_eq!(render(&localizer, message("kept"), &[]), "Unrelated");

    localizer
        .add_resource_overriding("title = Compiled again\n    .label = Fast label")
        .unwrap();
    check(&localizer, None, "Compiled again");
    check(&localizer, Some("label"), "Fast label");
    assert!(matches!(
        localizer.add_resource_overriding("title = Broken {"),
        Err(CatalogError::Parse { index: 3, .. })
    ));
    assert_eq!(localizer.revision(), 3);
    check(&localizer, None, "Compiled again");

    localizer
        .add_resource_overriding("title = Shadowed\n-title = Now a term")
        .unwrap();
    check(&localizer, None, "Fallback");
    check(&localizer, Some("label"), "Fallback attribute");
    localizer.add_resource_overriding("title = Final").unwrap();
    check(&localizer, None, "Final");
}

#[test]
fn an_unsupported_override_leaves_a_compiled_catalog_unchanged() {
    let mut localizer = FluentLocalizer::new(catalog("en", "title = Original"));
    assert!(matches!(
        localizer.add_resource_overriding("title = New\nother = { ECHO() }"),
        Err(CatalogError::UnsupportedPattern { index: 1, .. })
    ));
    assert_eq!(localizer.revision(), 0);
    assert_eq!(render(&localizer, message("title"), &[]), "Original");
}

#[test]
fn missing_key_hook_observes_only_missing_patterns_after_fallbacks() {
    let misses = Arc::new(Mutex::new(Vec::new()));
    let mut localizer = FluentLocalizer::new(catalog(
        "en",
        "present = Primary\nbroken = Partial { $unbound }",
    ));
    localizer.set_fallbacks([catalog("fr", "present = Fallback\n    .label = Label")]);
    localizer.on_missing_key({
        let misses = Arc::clone(&misses);
        move |key, attr| {
            misses
                .lock()
                .unwrap()
                .push((key.to_owned(), attr.map(str::to_owned)))
        }
    });

    assert_eq!(
        render(
            &localizer,
            Message {
                attr: Some("label"),
                ..message("present")
            },
            &[],
        ),
        "Label"
    );
    assert!(misses.lock().unwrap().is_empty());
    let mut out = String::new();
    assert!(matches!(
        write(&localizer, message("broken"), &[], &mut out),
        Err(FormatError::MissingArgument("unbound"))
    ));
    for (key, attr) in [("unknown", None), ("present", Some("gone"))] {
        assert!(matches!(
            write(
                &localizer,
                Message {
                    attr,
                    ..message(key)
                },
                &[],
                &mut out
            ),
            Err(FormatError::MissingPattern)
        ));
    }
    assert!(out.is_empty());
    assert_eq!(
        *misses.lock().unwrap(),
        [
            ("unknown".into(), None),
            ("present".into(), Some("gone".into()))
        ]
    );
}

#[test]
fn resolves_requested_attributes_and_uses_each_fallbacks_plural_rules() {
    let mut localizer = FluentLocalizer::new(catalog(
        "ar-eg",
        r#"
panel = النافذة
    .label = Partial { $unbound }
"#,
    ));
    assert_eq!(
        (
            localizer.revision(),
            localizer.locale(),
            localizer.direction()
        ),
        (0, "ar-EG", Direction::Rtl)
    );
    localizer.set_fallbacks([
        catalog(
            "pl",
            r#"
panel = Panel
    .label = { $number ->
        [few] Kilka
       *[other] Inne
    }
    .tooltip = Podpowiedź
"#,
        ),
        catalog(
            "en",
            "panel = Panel\n    .label = English\n    .hint = Hint",
        ),
    ]);
    let values = [("number", UiValue::I64(2))];
    for (attr, expected) in [
        (None, "النافذة"),
        (Some("label"), "Kilka"),
        (Some("tooltip"), "Podpowiedź"),
        (Some("hint"), "Hint"),
    ] {
        assert_eq!(
            render(
                &localizer,
                Message {
                    attr,
                    ..message("panel")
                },
                &values
            ),
            expected
        );
    }
    assert_eq!(localizer.revision(), 1);
    localizer.set_primary(catalog("ar-Latn", "panel = Latin"));
    assert_eq!(
        (
            localizer.revision(),
            localizer.locale(),
            localizer.direction()
        ),
        (2, "ar-Latn", Direction::Ltr)
    );
    localizer.set_primary(catalog("ar-Latn", "panel = Updated"));
    assert_eq!(localizer.revision(), 3);
    assert_eq!(render(&localizer, message("panel"), &[]), "Updated");
}

#[test]
fn reports_catalog_and_format_errors_and_rolls_back_output() {
    assert!(matches!(
        FluentCatalog::new("!", ["a = A"]),
        Err(CatalogError::Locale { .. })
    ));
    assert!(matches!(
        FluentCatalog::new("en", ["a = A", "broken = {"]),
        Err(CatalogError::Parse { index: 1, .. })
    ));
    assert!(matches!(
        FluentCatalog::new("en", ["a = A", "a = B"]),
        Err(CatalogError::Resource { index: 1, .. })
    ));

    let excessive = format!("excessive = {}", "{ $name }".repeat(101));
    let localizer = FluentLocalizer::new(FluentCatalog::with_full_resolver("en", [
        "absent-attr = Text\nmissing-arg = Partial { $name }\nbroken-ref = Partial { unknown }",
        &excessive,
    ]).unwrap());
    let mut out = String::from("keep ");
    for (key, attr, args) in [
        ("absent-attr", Some("unknown"), &[][..]),
        ("missing-arg", None, &[("name", UiValue::F64(f64::NAN))][..]),
        ("broken-ref", None, &[]),
        ("excessive", None, &[("name", UiValue::from("Ada"))][..]),
    ] {
        let error = write(
            &localizer,
            Message {
                attr,
                ..message(key)
            },
            args,
            &mut out,
        )
        .unwrap_err();
        match key {
            "absent-attr" => assert!(matches!(error, FormatError::MissingPattern)),
            "missing-arg" => assert!(matches!(error, FormatError::MissingArgument("name"))),
            _ => assert!(
                matches!(error, FormatError::Resolve { locale: "en", errors } if !errors.is_empty())
            ),
        }
        assert_eq!(out, "keep ");
    }
}
