use std::sync::Arc;

use fret_core::{
    ClipPath,
    layout::{Direction, Length},
};
use fret_data::{
    BlueprintDraft, DataStore, MountId, PatchOp, PathId, SandboxPolicy, SourceStore, UiValue,
    ValueKind,
    asset::{AssetBytes, AssetLoader, AssetUri, LoadOutcome, MemoryAssetProvider},
    expr::{
        CatalogSignature, CompiledExpr, EvalError, EvalScratch, ExprOptions, ExprType,
        LocalizationProfile, PathAccess, PathAccessError, VectorChannel,
    },
    i18n::{L10nRequest, Localizer},
    parse_blueprint,
};
use fret_render::Color;

fn compile(source: &str) -> CompiledExpr {
    CompiledExpr::compile_expr_with_access(source, |_| Err(PathAccessError::InvalidPath))
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn evaluate(expr: &CompiledExpr, values: &[UiValue]) -> UiValue {
    expr.try_evaluate(values, None, &mut EvalScratch::default())
        .unwrap()
}

#[test]
fn only_explicit_format_strings_interpolate() {
    for (source, expected) in [
        (r#""{hp} $(ignored) \u{1F600}""#, "{hp} $(ignored) 😀"),
        (r##"r#"{hp} $(ignored) \n"#"##, r"{hp} $(ignored) \n"),
        (
            r#"f"{{HP}} {true ? 2.125 : hp:.2} \u{1F600}""#,
            "{HP} 2.12 😀",
        ),
        (
            r#"f"{18446744073709551615u64:.2}""#,
            "18446744073709551615.00",
        ),
        ("{2.375:.2}", "2.38"),
        (r#"/* note */ f"{1}""#, "1"),
    ] {
        let expr = CompiledExpr::compile_template_with_access(source, |name| {
            assert_eq!(name, "hp");
            Ok(PathAccess::whole(PathId(1)))
        })
        .unwrap();
        assert_eq!(
            evaluate(&expr, &[UiValue::Null, UiValue::I64(7)]).as_str(),
            Some(expected),
            "{source}"
        );
    }
}

#[test]
fn precision_rejects_dynamic_non_numeric_operands() {
    let expr = CompiledExpr::compile_expr_with_access(r#"f"{flag:.2}""#, |_| {
        Ok(PathAccess::whole(PathId(1)))
    })
    .unwrap();
    assert_eq!(
        expr.try_evaluate(
            &[UiValue::Null, UiValue::Bool(true)],
            None,
            &mut EvalScratch::default(),
        ),
        Err(EvalError::InvalidOperand)
    );
}

#[test]
fn integer_boundaries_are_checked_without_binary64_rounding() {
    use UiValue::{Bool, I64, U64};
    for (source, expected) in [
        ("18446744073709551615", U64(u64::MAX)),
        ("18446744073709551614u64 + 1", U64(u64::MAX)),
        ("18446744073709551615u64 / 3u64", U64(u64::MAX / 3)),
        (
            "18446744073709551615u64 > 18446744073709551614u64",
            Bool(true),
        ),
        ("9007199254740993u64 != 9007199254740992.0", Bool(true)),
        ("-9223372036854775808", I64(i64::MIN)),
        ("50 % 3", I64(2)),
    ] {
        assert_eq!(evaluate(&compile(source), &[]), expected, "{source}");
    }
    for source in [
        "2xs",
        "50%2",
        "18446744073709551616u64",
        "-1u64",
        "0x10",
        "1 < 2 < 3",
    ] {
        assert!(
            CompiledExpr::compile_expr_with_access(source, |_| unreachable!()).is_err(),
            "{source}"
        );
    }
    assert_eq!(
        compile("9007199254740993u64 + 1.0").try_evaluate(&[], None, &mut EvalScratch::default()),
        Err(EvalError::InexactUnsigned)
    );
}

#[test]
fn mixed_signed_integer_and_number_order_is_exact() {
    for (source, expected) in [
        ("9007199254740993 > 9007199254740992.0", true),
        ("9007199254740993 <= 9007199254740992.0", false),
        ("9007199254740992.0 < 9007199254740993", true),
        ("9007199254740992.0 >= 9007199254740993", false),
        ("-9007199254740993 < -9007199254740992.0", true),
        ("9223372036854775807 < 9223372036854775808.0", true),
        ("-9223372036854775808 >= -9223372036854775808.0", true),
        ("-9223372036854775808 > -9223372036854777856.0", true),
        ("-3 > -3.5", true),
        ("3 < 3.5", true),
        ("0 >= -0.0", true),
        ("-0.0 <= 0", true),
    ] {
        assert_eq!(
            evaluate(&compile(source), &[]),
            UiValue::Bool(expected),
            "{source}"
        );
    }
}

#[test]
fn queries_and_capabilities_record_static_reads() {
    let source = r#"[$(space.md), $(app::space["2xs"]), $(app::font.size-2xs), $(app::font["size-2xs"]),
        $(app::font["size.with.dot"]), $(env.color-scheme), $(env.reduced-motion), $(input.device),
        $(input.hud.device), $(self.width), $(self.available-width), provided(open), connected(open),
        local_route(open), has_slot("footer"), slot_has_output("footer")]"#;
    let mut paths = Vec::new();
    let expr = CompiledExpr::compile_expr_with_access(source, |name| {
        paths.push(name.to_owned());
        Ok(PathAccess::whole(PathId(
            if name == "$app::font.size-2xs" {
                3
            } else {
                paths.len() as u32
            },
        )))
    })
    .unwrap();
    assert_eq!(
        paths,
        [
            "$space.md",
            "$app::space.2xs",
            "$app::font.size-2xs",
            "$app::font.size-2xs",
            "$app::font[\"size.with.dot\"]",
            "$env.color-scheme",
            "$env.reduced-motion",
            "$input.device",
            "$input.hud.device",
            "@provided:open",
            "@connected:open",
            "@local_route:open",
            "@slot:footer",
            "@slot_has_output:footer"
        ]
    );
    assert_eq!(expr.dependencies().count(), paths.len() - 1);
    for source in [
        "$(self.secret)",
        "$(env.secret)",
        "$(input.device.extra)",
        "provided(null)",
        "has_slot(name)",
        "$space.md",
    ] {
        assert!(
            CompiledExpr::compile_expr_with_access(source, |_| unreachable!()).is_err(),
            "{source}"
        );
    }
}

#[test]
fn static_and_dynamic_postfix_access_are_distinct() {
    let expr =
        CompiledExpr::compile_expr_with_access(
            "vector[0] + rows[index].count",
            |name| match name {
                "vector[0]" => Ok(PathAccess {
                    base: PathId(1),
                    channel: Some(VectorChannel::X),
                }),
                "rows" => Ok(PathAccess::whole(PathId(2))),
                "index" => Ok(PathAccess::whole(PathId(3))),
                _ => Err(PathAccessError::InvalidPath),
            },
        )
        .unwrap();
    assert_eq!(
        expr.path_accesses().collect::<Vec<_>>(),
        [
            PathAccess {
                base: PathId(1),
                channel: Some(VectorChannel::X)
            },
            PathAccess::whole(PathId(2)),
            PathAccess::whole(PathId(3)),
        ]
    );
    let rows = evaluate(&compile("[{count: 7}]"), &[]);
    assert_eq!(
        evaluate(
            &expr,
            &[
                UiValue::Null,
                UiValue::Vec2([2.0, 3.0]),
                rows,
                UiValue::I64(0)
            ]
        ),
        UiValue::F64(9.0)
    );
    assert_eq!(
        evaluate(&compile("{item: [7]}[\"item\"][0]"), &[]),
        UiValue::I64(7)
    );
}

#[test]
fn match_checks_exhaustiveness_and_evaluates_one_arm() {
    assert_eq!(
        evaluate(&compile("match (1 < 2) { true => 9, false => 1 % 0 }"), &[]),
        UiValue::I64(9)
    );
    assert_eq!(
        evaluate(
            &compile("match (18446744073709551615u64) { 18446744073709551615 => 9, _ => 1 % 0 }"),
            &[]
        ),
        UiValue::I64(9)
    );
    for source in [
        "match (1) { 1 => 2 }",
        "match (1) { 1 => 2, 1u64 => 3, _ => 4 }",
        "match (1) { _ => 2, 1 => 3 }",
        "match (1) { 1 => 2, _ => \"wrong type\" }",
        "1 ? 2 : 3",
    ] {
        assert!(
            CompiledExpr::compile_expr_with_access(source, |_| unreachable!()).is_err(),
            "{source}"
        );
    }
    let expr = CompiledExpr::compile_expr_with_access(
        "match (kind) { \"yes\" => yes, _ => no }",
        |name| {
            Ok(PathAccess::whole(PathId(match name {
                "kind" => 1,
                "yes" => 2,
                "no" => 3,
                _ => unreachable!(),
            })))
        },
    )
    .unwrap();
    assert_eq!(
        expr.dependencies().collect::<Vec<_>>(),
        [PathId(1), PathId(2), PathId(3)]
    );
    assert_eq!(
        expr.static_kind(|id| Some(if id == PathId(1) {
            ValueKind::Str
        } else {
            ValueKind::I64
        })),
        Some(ValueKind::I64)
    );
}

#[test]
fn module_match_uses_declared_types_and_nullability() {
    let check = |declarations: &str, params: &str, expression: &str| {
        parse_blueprint(&format!(
            "@fret(1)\n{declarations}\ntemplate Main {{\n{params}\ntext({expression})\n}}"
        ))
        .unwrap()
        .compile(&[])
    };
    let binary = r#"match (enabled) { true => "on", false => "off" }"#;
    let nullable = r#"match (enabled) { true => "on", false => "off", null => "unset" }"#;
    let narrowed = r#"match (enabled ?? false) { true => "on", false => "off" }"#;
    for (declarations, params) in [
        ("extern enabled: Bool", ""),
        (r#"extern enabled: Bool = "view.enabled""#, ""),
        ("state enabled: Bool = true", ""),
        ("computed enabled: Bool = true", ""),
        ("", "param enabled: Bool"),
    ] {
        check(declarations, params, binary).unwrap();
    }
    for (declarations, params) in [("extern enabled: Bool?", ""), ("", "param enabled: Bool?")] {
        assert!(check(declarations, params, binary).is_err());
        check(declarations, params, nullable).unwrap();
        check(declarations, params, narrowed).unwrap();
    }
    assert!(
        check(
            "extern mode: String",
            "",
            r#"match (mode) { "on" => "on" }"#
        )
        .is_err()
    );
    check(
        "extern mode: String",
        "",
        r#"match (mode) { "on" => "on", _ => "off" }"#,
    )
    .unwrap();
    for expression in [
        "match (enabled) { true => label, false => count }",
        "match (enabled) { true => null, false => label, _ => count }",
    ] {
        let error = check(
            "extern enabled: Bool\nextern label: String\nextern count: Int",
            "",
            expression,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("arm types do not unify"),
            "{error}"
        );
    }
}

struct Catalog {
    success: bool,
}

impl Localizer for Catalog {
    fn revision(&self) -> u64 {
        1
    }
    fn locale(&self) -> &str {
        "he"
    }
    fn direction(&self) -> Direction {
        Direction::Rtl
    }
    fn format(&self, request: &L10nRequest<'_>, out: &mut String) -> bool {
        assert_eq!(
            (request.key, request.attr, request.domain),
            ("menu.save", Some("hint"), Some("shell"))
        );
        assert!(request.args().eq([("count", &UiValue::U64(u64::MAX))]));
        out.push('\u{2068}');
        if self.success {
            out.push_str("save\u{2069}");
        }
        self.success
    }
}

#[test]
fn localization_preserves_isolates_and_rolls_back_failed_output() {
    let expr = compile(
        r#"f"[ {t("menu.save", fallback: "fallback", args: {count: 18446744073709551615u64}, attr: "hint", domain: "shell")} ]""#,
    );
    assert_eq!(
        expr.dependencies().collect::<Vec<_>>(),
        [PathId::LOCALE_REV]
    );
    let mut calls = 0;
    expr.visit_localizations(|call| {
        assert_eq!(call.names, ["count"]);
        assert_eq!(call.range.unwrap().0, 5);
        calls += 1;
    });
    assert_eq!(calls, 1);
    for (success, expected) in [(true, "[ \u{2068}save\u{2069} ]"), (false, "[ fallback ]")] {
        let value = expr
            .try_evaluate(&[], Some(&Catalog { success }), &mut EvalScratch::default())
            .unwrap();
        assert_eq!(value.as_str(), Some(expected));
    }
    for source in [
        r#"t(domain: "app")"#,
        r#"t("k", attr: "x", attr: "x")"#,
        r#"t("k", args: {a: 1, a: 2})"#,
        r#"t("k", args: null)"#,
        r#"t("k", plural: 2)"#,
        r#"t("k", fallback: f"{1}")"#,
    ] {
        assert!(
            CompiledExpr::compile_expr_with_access(source, |_| unreachable!()).is_err(),
            "{source}"
        );
    }
}

#[test]
fn module_localization_verifies_pinned_catalogs_before_allowing_fallback() {
    let localization = LocalizationProfile {
        default_domain: Some("shell".into()),
        catalogs: Some(Arc::from([
            CatalogSignature {
                domain: Some("shell".into()),
                key: "menu.save".into(),
                attr: Some("hint".into()),
                has_base_message: true,
                arguments: Arc::from([("count".into(), ExprType::new(ValueKind::U64, false))]),
            },
            CatalogSignature {
                domain: Some("shell".into()),
                key: "menu.incomplete".into(),
                attr: Some("hint".into()),
                has_base_message: false,
                arguments: Arc::default(),
            },
        ])),
        strict: true,
    };
    let check = |expression: &str, localization: LocalizationProfile| {
        let source = format!("@fret(1)\nextern count: u64\ntemplate Main {{ text({expression}) }}");
        parse_blueprint(&source)
            .unwrap()
            .with_localization(0, localization)
            .compile(&[])
    };
    let text = r#"t("menu.save", attr: "hint", args: {count: count}, fallback: "offline")"#;
    check(text, localization.clone()).unwrap();
    for (source, expected) in [
        (
            r#"t("menu.missing", fallback: "offline")"#,
            "unknown localization",
        ),
        (
            r#"t("menu.save", attr: "missing", fallback: "offline")"#,
            "unknown localization",
        ),
        (
            r#"t("menu.save", attr: "hint", args: {other: 1u64})"#,
            "argument names",
        ),
        (
            r#"t("menu.save", attr: "hint", args: {count: "1"})"#,
            "argument type",
        ),
        (
            r#"t("menu.incomplete", attr: "hint", fallback: "offline")"#,
            "required base message",
        ),
        (
            r#"t("menu.save", domain: "other", fallback: "offline")"#,
            "unverified",
        ),
    ] {
        let error = check(source, localization.clone()).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
    let unverified = LocalizationProfile {
        catalogs: None,
        ..localization.clone()
    };
    assert!(
        check(text, unverified.clone())
            .unwrap_err()
            .to_string()
            .contains("unverified")
    );
    check(
        text,
        LocalizationProfile {
            strict: false,
            ..unverified
        },
    )
    .unwrap();

    let expr = CompiledExpr::compile_expr_with_options(
        text,
        |_| Ok(PathAccess::whole(PathId(1))),
        |_| Some(ExprType::new(ValueKind::U64, false)),
        ExprOptions {
            localization: Some(&localization),
            ..Default::default()
        },
    )
    .unwrap();
    expr.visit_localizations(|call| assert_eq!(call.domain, Some("shell")));
    let payload = [UiValue::Null, UiValue::U64(u64::MAX)];
    let value = expr
        .try_evaluate(
            &payload,
            Some(&Catalog { success: false }),
            &mut EvalScratch::default(),
        )
        .unwrap();
    assert_eq!(value.as_str(), Some("offline"));
}

#[test]
fn localization_profile_is_selected_by_the_declaring_asset() {
    let mut provider = MemoryAssetProvider::default();
    let root = "root.fret";
    let leaf = "leaf.fret";
    let root_source = r#"@fret(1)
import "leaf.fret" as leaf
template Main { text(t("welcome")); leaf::Leaf; }
"#;
    let leaf_source = r#"@fret(1)
export template Leaf { text(t("welcome", args: {count: 1u64})); }
"#;
    provider
        .insert(root, AssetBytes::Static(root_source.as_bytes()))
        .unwrap();
    provider
        .insert(leaf, AssetBytes::Static(leaf_source.as_bytes()))
        .unwrap();
    let profile = |domain: &str, arguments| LocalizationProfile {
        default_domain: Some(domain.into()),
        catalogs: Some(Arc::from([CatalogSignature {
            domain: Some(domain.into()),
            key: "welcome".into(),
            attr: None,
            has_base_message: true,
            arguments,
        }])),
        strict: false,
    };
    let root = AssetUri::new(root).unwrap();
    let leaf = AssetUri::new(leaf).unwrap();
    let mut sources = SourceStore::default();
    let mut check = |include_leaf| {
        let mut loader = AssetLoader::new(&mut provider, &mut sources)
            .with_strict_catalogs()
            .with_module_localization(root.clone(), profile("root", Arc::default()));
        if include_leaf {
            loader = loader.with_module_localization(
                leaf.clone(),
                profile(
                    "leaf",
                    Arc::from([("count".into(), ExprType::new(ValueKind::U64, false))]),
                ),
            );
        }
        let LoadOutcome::Ready(blueprint) = loader.load(&root).unwrap() else {
            panic!("expected ready source");
        };
        blueprint.compile(&[])
    };
    assert!(check(false).unwrap_err().to_string().contains("unverified"));
    check(true).unwrap();
}

#[test]
fn pure_intrinsics_share_exact_values_and_bounded_constructors() {
    let lists = compile(
        r#"filter_contains([{label: "ax"}, {label: "Y"}, {label: "AX"}], "label", " Ax ")"#,
    );
    let result = evaluate(&lists, &[]);
    let labels = result
        .as_list()
        .unwrap()
        .iter()
        .map(|item| item.as_object().unwrap()["label"].as_str().unwrap());
    assert!(labels.eq(["ax", "AX"]));
    assert_eq!(
        evaluate(&compile(r#"filter_contains(null, "label", "")"#), &[]),
        UiValue::Null
    );
    let list: Arc<[UiValue]> = Arc::from([UiValue::I64(1)]);
    let expr =
        CompiledExpr::compile_expr_with_access(r#"filter_contains(items, "label", "  ")"#, |_| {
            Ok(PathAccess::whole(PathId(1)))
        })
        .unwrap();
    let UiValue::List(result) = evaluate(&expr, &[UiValue::Null, UiValue::List(list.clone())])
    else {
        panic!("expected a list")
    };
    assert!(Arc::ptr_eq(&result, &list));
    assert_eq!(evaluate(&compile("len(null)"), &[]), UiValue::I64(0));
    assert_eq!(
        evaluate(&compile("min(20px, 16px)"), &[]),
        UiValue::Length(Length::Px(16.0))
    );
    assert_eq!(
        evaluate(&compile("repeat(3, minmax(0px, 1fr))"), &[]).as_str(),
        Some("repeat(3, minmax(0px, 1fr))")
    );
    let polygon = evaluate(&compile("polygon([0%, 0%], [100%, 0%], [0%, 100%])"), &[]);
    assert!(matches!(
        ClipPath::parse(polygon.as_str().unwrap()),
        Some(Some(_))
    ));
    for (source, prefix) in [
        (
            "linear_gradient(0deg, #000, #fff)",
            "linear-gradient(0rad, ",
        ),
        ("radial_gradient(#000, #fff)", "radial-gradient("),
        ("wave(0.8, 0.5, 5)", "wave("),
        ("shake(0.45, 12)", "shake("),
        ("jitter(1.2, 10)", "jitter("),
    ] {
        assert!(
            evaluate(&compile(source), &[])
                .as_str()
                .unwrap()
                .starts_with(prefix)
        );
    }
    let color = evaluate(&compile("mix(transparent, #00f, 0.5)"), &[])
        .as_color()
        .unwrap();
    assert_eq!(color, Color::from_linear(0.0, 0.0, 1.0, 0.5));
    assert_eq!(
        compile("repeat(1025, minmax(0px, 1fr))").try_evaluate(
            &[],
            None,
            &mut EvalScratch::default()
        ),
        Err(EvalError::InvalidOperand)
    );
}

#[test]
fn runtime_reports_invalid_dynamic_types() {
    let resolve = |_: &str| Ok(PathAccess::whole(PathId(1)));
    let condition = CompiledExpr::compile_expr_with_access("flag ? 1 : 2", resolve).unwrap();
    assert_eq!(
        condition.try_evaluate(
            &[UiValue::Null, UiValue::I64(1)],
            None,
            &mut EvalScratch::default()
        ),
        Err(EvalError::InvalidOperand)
    );
    let error =
        CompiledExpr::compile_expr_with_access(r#"["😀", 2xs]"#, |_| unreachable!()).unwrap_err();
    assert_eq!(error.offset, 9);
}

#[test]
fn filter_charges_all_scans_and_lowercased_bytes_in_one_evaluation() {
    let one = r#"filter_contains([{label: "İ"}, {label: "X"}], "label", "i")"#;
    let single = format!("len({one})");
    let repeated = format!("len({one}) + len({one})");
    let chained = format!(r#"len(filter_contains({one}, "label", "i"))"#);
    let evaluate = |source: &str, max_filter_items, max_filter_bytes, scratch: &mut EvalScratch| {
        CompiledExpr::compile_expr_with_options(
            source,
            |_| unreachable!(),
            |_| None,
            ExprOptions {
                max_filter_items,
                max_filter_bytes,
                ..Default::default()
            },
        )
        .unwrap()
        .try_evaluate(&[], None, scratch)
    };
    let mut scratch = EvalScratch::default();
    for (source, items, bytes, expected) in [
        (single.as_str(), 2, 5, Ok(UiValue::I64(1))),
        (&repeated, 3, usize::MAX, Err(EvalError::ListScanLimit)),
        (&chained, 2, usize::MAX, Err(EvalError::ListScanLimit)),
        (&repeated, 4, 9, Err(EvalError::StringLimit)),
        (&chained, 3, 8, Err(EvalError::StringLimit)),
        (&repeated, 4, 10, Ok(UiValue::I64(2))),
    ] {
        assert_eq!(evaluate(source, items, bytes, &mut scratch), expected);
    }
    let expr = CompiledExpr::compile_expr_with_access(
        r#"len(filter_contains(items, "label", "x"))"#,
        |_| Ok(PathAccess::whole(PathId(1))),
    )
    .unwrap();
    assert_eq!(
        expr.try_evaluate(
            &[
                UiValue::Null,
                UiValue::List(vec![UiValue::Null; 65_537].into())
            ],
            None,
            &mut scratch,
        ),
        Ok(UiValue::I64(0))
    );
}

#[test]
fn structural_expression_uses_the_mounted_sandbox_scan_budget() {
    let source = r#"@fret(1)
template Main {
    if (len(filter_contains([{label: "x"}, {label: "y"}], "label", "x"))
        + len(filter_contains([{label: "x"}, {label: "y"}], "label", "x")) == 2) {
        text("visible");
    }
}
"#;
    let draft = BlueprintDraft::new(parse_blueprint(source).unwrap());
    let namespace = MountId("mod.expr".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.limits.max_for_items = 3;
    let mount = |policy: &SandboxPolicy| {
        draft.mount(
            &mut fret_core::UiTree::new(),
            &mut DataStore::new(),
            "Main",
            Some(namespace.clone()),
            policy,
        )
    };
    let issues = mount(&policy).unwrap_err();
    assert_eq!(
        issues[0].kind,
        fret_data::ValidationKind::Limit(fret_data::SandboxLimit::ForItems)
    );
    policy.limits.max_for_items = 4;
    assert!(mount(&policy).is_ok());
}

#[test]
fn set_computed_validates_a_bounded_hard_newline_fragment() {
    let mut draft = BlueprintDraft::new(
        parse_blueprint("@fret(1)\ncomputed count: Int = 1\ntemplate Main { text(f\"{count}\") }")
            .unwrap(),
    );
    let mut tree = fret_core::UiTree::new();
    let mut store = DataStore::default();
    let namespace = MountId("mod.expr".into());
    let policy =
        SandboxPolicy::for_mount(namespace.clone()).with_parse_limits(fret_syntax::ParseLimits {
            max_bytes: 32,
            max_depth: 8,
            ..Default::default()
        });
    let mut mounted = draft
        .mount(&mut tree, &mut store, "Main", Some(namespace), &policy)
        .unwrap();
    let mut replace = |expression: &str| {
        draft.apply(
            &mut tree,
            &mut store,
            &mut mounted,
            &policy,
            [PatchOp::SetComputed {
                path: "count".into(),
                expression: expression.into(),
            }],
        )
    };
    replace("(1 +\n2)").unwrap();
    replace("1 +\n2").unwrap();
    for source in [
        "1\n+2",
        "1;",
        "1\ncomputed injected: Int = 2",
        "(((((((((1)))))))))",
        "1 /*                                    */",
    ] {
        assert!(replace(source).is_err(), "{source}");
    }
}

#[test]
fn unqualified_interpolation_rejects_boolean_values() {
    let expr = CompiledExpr::compile_expr_with_access(r#"f"{flag}""#, |_| {
        Ok(PathAccess::whole(PathId(1)))
    })
    .unwrap();
    assert_eq!(
        expr.try_evaluate(
            &[UiValue::Null, UiValue::Bool(true)],
            None,
            &mut EvalScratch::default(),
        ),
        Err(EvalError::InvalidOperand)
    );
}
