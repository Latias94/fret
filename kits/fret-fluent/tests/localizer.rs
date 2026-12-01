use std::sync::Mutex;

use fluent_bundle::{
    FluentArgs, FluentResource, FluentValue, concurrent::FluentBundle, memoizer::MemoizerKind,
};
use fret_core::{UiTree, layout::Direction};
use fret_data::{
    DataStore, PathId, UiValue,
    expr::{CompiledExpr, EvalScratch},
    i18n::{L10nRequest, Localizer},
};
use fret_fluent::{CatalogError, FluentCatalog, FluentInteger, FluentLocalizer, FormatError};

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

fn expression(source: &str) -> CompiledExpr {
    CompiledExpr::compile_expr(source, |path| match path {
        "user" => PathId(1),
        "amount" => PathId(2),
        "enabled" => PathId(3),
        _ => panic!("unexpected path {path}"),
    })
    .unwrap()
}

fn evaluate(localizer: &dyn Localizer, source: &str, values: &[UiValue]) -> UiValue {
    expression(source).evaluate(values, Some(localizer), &mut EvalScratch::default(), None)
}

struct Observe<F>(F);

impl<F> Localizer for Observe<F>
where
    F: Fn(&L10nRequest<'_>, &mut String) -> bool + Send + Sync,
{
    fn revision(&self) -> u64 {
        0
    }

    fn locale(&self) -> &str {
        "en"
    }

    fn direction(&self) -> Direction {
        Direction::Ltr
    }

    fn format(&self, request: &L10nRequest<'_>, out: &mut String) -> bool {
        (self.0)(request, out)
    }
}

#[test]
fn domains_group_catalogs_and_expose_context_and_plural_to_both_resolvers() {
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

    let probe = Observe(|request: &L10nRequest<'_>, out: &mut String| {
        out.reserve(64);
        let allocations = allocation_counter::measure(|| assert!(localizer.format(request, out)));
        assert_eq!(allocations.count_total, 0);
        true
    });
    for (number, expected) in [
        (UiValue::I64(9_007_199_254_740_993), "Exact count"),
        (UiValue::I64(1), "One item"),
        (UiValue::F64(1.25), "One item"),
        (UiValue::F64(2.25), "2.25 items"),
    ] {
        assert_eq!(
            evaluate(
                &probe,
                "t('items', domain='inventory', context='toolbar', plural=amount, count=0)",
                &[UiValue::Null, UiValue::Null, number],
            ),
            UiValue::from(expected)
        );
    }
    for (source, expected) in [
        ("t('items')", "Default domain"),
        (
            "t('items', domain='inventory', context='other', plural=2)",
            "All items",
        ),
        (
            "t('items', domain='inventory', attr='short', context='toolbar', plural=2)",
            "toolbar / 2",
        ),
        (
            "t('items', domain='unknown', fallback='Unknown domain')",
            "Unknown domain",
        ),
        (
            "t('default-only', domain='inventory', fallback='Missing pattern')",
            "Missing pattern",
        ),
    ] {
        assert_eq!(
            evaluate(&localizer, source, &[]),
            UiValue::from(expected),
            "{source}"
        );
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
                UiValue::Null,
                UiValue::Str("أمل".into()),
                UiValue::F64(number),
                UiValue::Bool(true),
            ];
            let probe = Observe(|request: &L10nRequest<'_>, out: &mut String| {
                let args = FluentArgs::from_iter([
                    ("name", FluentValue::from("أمل")),
                    ("on", FluentValue::from("true")),
                    ("number", FluentValue::from(number)),
                ]);
                let message = reference.get_message(request.key).unwrap();
                let pattern = match request.attr {
                    Some(attr) => message.get_attribute(attr).unwrap().value(),
                    None => message.value().unwrap(),
                };
                let mut expected = String::new();
                let mut errors = Vec::new();
                reference
                    .write_pattern(&mut expected, pattern, Some(&args), &mut errors)
                    .unwrap();
                assert!(errors.is_empty(), "{errors:?}");
                assert!(localizer.format(request, out));
                assert_eq!(
                    out.as_str(),
                    expected.as_str(),
                    "{locale} {} {number}",
                    request.key
                );
                true
            });
            for source in [
                "t('ready')",
                "t('greeting', name=user)",
                "t('greeting', number=amount, attr='details', on=enabled, name=user)",
                "t('status', on=enabled)",
                "t('count', number=amount)",
                "t('ordered', number=amount)",
                "t('precision', number=amount)",
            ] {
                evaluate(&probe, source, &values);
            }
        }
    }
}

#[test]
fn changing_variables_and_plural_categories_allocate_zero_with_reserved_output() {
    let localizer = FluentLocalizer::new(catalog("pl-PL", COMMON));
    let buffer = Mutex::new(String::with_capacity(128));
    let probe = Observe(|request: &L10nRequest<'_>, out: &mut String| {
        let mut buffer = buffer.lock().unwrap();
        buffer.clear();
        let allocations = allocation_counter::measure(|| {
            assert!(localizer.format(request, &mut buffer));
        });
        assert_eq!(allocations.count_total, 0, "{}", request.key);
        assert_eq!(allocations.bytes_total, 0, "{}", request.key);
        out.push_str(&buffer);
        true
    });
    let greeting =
        expression("t('greeting', attr='details', number=amount, on=enabled, name=user)");
    let count = expression("t('count', number=amount)");
    let mut scratch = EvalScratch::default();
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
            UiValue::Null,
            UiValue::Str(name.as_str().into()),
            number,
            UiValue::Bool(enabled),
        ];
        let actual = greeting.evaluate(&values, Some(&probe), &mut scratch, None);
        let expected = format!(
            "\u{2068}{name}\u{2069} / \u{2068}{display}\u{2069} / \u{2068}{enabled}\u{2069} / \u{2068}-2.50\u{2069}"
        );
        assert_eq!(actual.as_str(), Some(expected.as_str()));
        let actual = count.evaluate(&values, Some(&probe), &mut scratch, None);
        assert_eq!(actual.as_str(), Some(plural.as_str()));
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
        (UiValue::F64(9_007_199_254_740_992.0), "Even"),
        (UiValue::I64(9_007_199_254_741_001), "One"),
    ] {
        assert_eq!(
            evaluate(
                &localizer,
                "t('choice', number=amount)",
                &[UiValue::Null, UiValue::Null, number],
            )
            .as_str(),
            Some(expected)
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
    let expr = expression("t('count', number=amount)");
    let mut scratch = EvalScratch::default();
    let buffer = Mutex::new(String::with_capacity(64));
    let probe = Observe(|request: &L10nRequest<'_>, out: &mut String| {
        let mut buffer = buffer.lock().unwrap();
        buffer.clear();
        let allocations = allocation_counter::measure(|| {
            assert!(localizer.format(request, &mut buffer));
        });
        assert_eq!(allocations.count_total, 0);
        out.push_str(&buffer);
        true
    });
    for (number, expected) in [
        (1e20_f64, "Multiple of a million"),
        (-1e20, "Multiple of a million"),
        (f64::from_bits(1e20_f64.to_bits() + 1), "Other"),
        (u64::MAX as f64, "Other"),
        (f64::MAX, "Other"),
    ] {
        assert_eq!(
            expr.evaluate(
                &[UiValue::Null, UiValue::Null, UiValue::F64(number)],
                Some(&probe),
                &mut scratch,
                None,
            )
            .as_str(),
            Some(expected)
        );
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
    let values = [UiValue::Null, UiValue::Str("Ada".into()), UiValue::I64(22)];
    for (source, expected) in [
        (
            "t('label', number=amount)",
            "Fret Widgets \u{2068}22.00\u{2069}",
        ),
        ("t('rank', number=amount)", "Second"),
        ("t('host', name=user)", "Ada"),
    ] {
        assert_eq!(
            evaluate(&localizer, source, &values).as_str(),
            Some(expected)
        );
    }
    assert_eq!(
        evaluate(
            &localizer,
            "t('label', number=amount)",
            &[UiValue::Null, UiValue::Null, UiValue::I64(i64::MAX)],
        )
        .as_str(),
        Some("Fret Widgets \u{2068}9223372036854775807.00\u{2069}")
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
    let buffer = Mutex::new(String::with_capacity(64));
    let probe = Observe(|request: &L10nRequest<'_>, out: &mut String| {
        let mut buffer = buffer.lock().unwrap();
        let allocations = allocation_counter::measure(|| {
            assert!(localizer.format(request, &mut buffer));
        });
        assert_eq!(allocations.count_total, 0);
        out.push_str(&buffer);
        true
    });
    assert_eq!(
        evaluate(
            &probe,
            "t('rank', number=amount)",
            &[
                UiValue::Null,
                UiValue::Null,
                UiValue::I64(9_007_199_254_741_023),
            ],
        )
        .as_str(),
        Some("\u{2068}9007199254741023.00\u{2069}rd")
    );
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
        for source in ["t('fast', number=amount)", "t('full', number=amount)"] {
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
                    evaluate(
                        &localizer,
                        source,
                        &[UiValue::Null, UiValue::Null, UiValue::I64(number)]
                    )
                    .as_str(),
                    Some(expected.as_str()),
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
    let check = |localizer: &FluentLocalizer, source: &str, expected: &str| {
        assert_eq!(evaluate(localizer, source, &[]).as_str(), Some(expected));
    };
    check(&localizer, "t('title')", "Old");
    check(&localizer, "t('title', attr='label')", "Cached");
    localizer
        .add_resource_overriding(
            "-brand = Replacement\ntitle = { -brand }\n    .label = { -brand }",
        )
        .unwrap();
    check(&localizer, "t('title')", "Replacement");
    check(&localizer, "t('title', attr='label')", "Replacement");
    check(&localizer, "t('title', attr='gone')", "Fallback gone");
    check(&localizer, "t('kept')", "Unrelated");

    localizer
        .add_resource_overriding("title = Compiled again\n    .label = Fast label")
        .unwrap();
    check(&localizer, "t('title')", "Compiled again");
    check(&localizer, "t('title', attr='label')", "Fast label");
    assert!(matches!(
        localizer.add_resource_overriding("title = Broken {"),
        Err(CatalogError::Parse { index: 3, .. })
    ));
    assert_eq!(localizer.revision(), 3);
    check(&localizer, "t('title')", "Compiled again");

    localizer
        .add_resource_overriding("title = Shadowed\n-title = Now a term")
        .unwrap();
    check(&localizer, "t('title')", "Fallback");
    check(&localizer, "t('title', attr='label')", "Fallback attribute");
    localizer.add_resource_overriding("title = Final").unwrap();
    check(&localizer, "t('title')", "Final");
}

#[test]
fn an_unsupported_override_leaves_a_compiled_catalog_unchanged() {
    let mut localizer = FluentLocalizer::new(catalog("en", "title = Original"));
    assert!(matches!(
        localizer.add_resource_overriding("title = New\nother = { ECHO() }"),
        Err(CatalogError::UnsupportedPattern { index: 1, .. })
    ));
    assert_eq!(localizer.revision(), 0);
    assert_eq!(
        evaluate(&localizer, "t('title')", &[]).as_str(),
        Some("Original")
    );
}

#[test]
fn missing_key_hook_observes_only_missing_patterns_after_fallbacks() {
    use std::sync::Arc;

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
        evaluate(&localizer, "t('present', attr='label')", &[]).as_str(),
        Some("Label")
    );
    assert!(misses.lock().unwrap().is_empty());
    for source in ["t('broken')", "t('unknown')", "t('present', attr='gone')"] {
        let mut expr = expression(source);
        expr.set_fallback(Some("Default"));
        assert_eq!(
            expr.evaluate(&[], Some(&localizer), &mut EvalScratch::default(), None)
                .as_str(),
            Some("Default")
        );
    }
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
    let values = [UiValue::Null, UiValue::Null, UiValue::I64(2)];
    for (source, expected) in [
        ("t('panel')", "النافذة"),
        ("t('panel', attr='label', number=amount)", "Kilka"),
        ("t('panel', attr='tooltip')", "Podpowiedź"),
        ("t('panel', attr='hint')", "Hint"),
    ] {
        assert_eq!(
            evaluate(&localizer, source, &values).as_str(),
            Some(expected)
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
    assert_eq!(
        evaluate(&localizer, "t('panel')", &[]).as_str(),
        Some("Updated")
    );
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
    let probe = Observe(|request: &L10nRequest<'_>, out: &mut String| {
        let mut partial = String::from("keep ");
        let error = localizer.try_format(request, &mut partial).unwrap_err();
        match request.key {
            "absent-attr" => assert!(matches!(error, FormatError::MissingPattern)),
            "missing-arg" => assert!(matches!(error, FormatError::MissingArgument("name"))),
            _ => assert!(
                matches!(error, FormatError::Resolve { locale: "en", errors } if !errors.is_empty())
            ),
        }
        assert_eq!(partial, "keep ");
        assert!(!localizer.format(request, out));
        assert!(out.is_empty());
        false
    });
    for source in [
        "t('absent-attr', attr='unknown')",
        "t('missing-arg', name=amount)",
        "t('broken-ref')",
        "t('excessive', name=user)",
    ] {
        let mut expr = expression(source);
        expr.set_fallback(Some("Fallback"));
        let values = [
            UiValue::Null,
            UiValue::Str("Ada".into()),
            UiValue::F64(f64::NAN),
        ];
        assert_eq!(
            expr.evaluate(&values, Some(&probe), &mut EvalScratch::default(), None)
                .as_str(),
            Some("Fallback")
        );
    }
}

#[test]
fn datastore_publishes_locale_direction_and_updates_localized_bindings() {
    let mut store = DataStore::new();
    let mut tree = UiTree::new();
    let title = store.path("title");
    store
        .replace_computed([(title, Some(expression("t('title')")))])
        .unwrap();
    for (locale, direction, expected) in [
        ("en", Direction::Ltr, "Fret"),
        ("ar", Direction::Rtl, "فريت"),
    ] {
        let source = format!("title = {expected}");
        store.set_localizer(Some(Box::new(FluentLocalizer::new(catalog(
            locale, &source,
        )))));
        assert_eq!(store.flush(&mut tree).derived_evaluated, 1);
        assert_eq!(
            (tree.root_locale(), tree.root_direction()),
            (Some(locale), direction)
        );
        assert_eq!(store.get(title).and_then(UiValue::as_str), Some(expected));
        assert_eq!(store.flush(&mut tree).derived_evaluated, 0);
    }
}
