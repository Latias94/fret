use UiValue::{F64, I64, Null, Object, Str, U64};
use fret_core::layout::Length;
use fret_data::{
    PathId, UiValue, ValueKind,
    expr::{
        CompiledExpr, EvalError, EvalScratch, NativeEnumCase, NativeExprOptions, NativeMatchDomain,
        NativePattern, NativePatternCase, NativeValueType, PathAccess, PathAccessError,
    },
};
use fret_syntax::{SyntaxKind, SyntaxNode};
use std::sync::Arc;

fn compile(source: &str) -> CompiledExpr {
    CompiledExpr::compile_native_expr_with_access(source, |_| Err(PathAccessError::InvalidPath))
        .unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn eval(expr: &CompiledExpr, values: &[UiValue]) -> UiValue {
    expr.try_evaluate(values, None, &mut EvalScratch::default())
        .unwrap()
}

fn reject(source: &str) {
    assert!(
        CompiledExpr::compile_native_expr_with_access(source, |_| Err(
            PathAccessError::InvalidPath
        ))
        .is_err(),
        "{source}"
    );
}

#[test]
fn signed_and_unsigned_magnitudes_are_exact() {
    for source in [
        "9223372036854775808",
        "18446744073709551615",
        "-9223372036854775809",
    ] {
        assert!(
            CompiledExpr::compile_native_expr_with_match_domains(
                source,
                |_| Err(PathAccessError::InvalidPath),
                |_| None,
                Default::default(),
                |_| None
            )
            .is_err(),
            "{source}"
        );
    }
    for (source, expected) in [
        ("9223372036854775807", I64(i64::MAX)),
        ("-9223372036854775808", I64(i64::MIN)),
        ("18446744073709551615u64", U64(u64::MAX)),
        ("9007199254740993u64", U64(9007199254740993)),
    ] {
        assert_eq!(eval(&compile(source), &[]), expected);
    }
    for source in [
        "-9223372036854775809",
        "18446744073709551616",
        "18446744073709551616u64",
        "1.0u64",
        "1e1u64",
        "-0u64",
        "1e309",
        "1e40px",
    ] {
        reject(source);
    }
}

#[test]
fn recovery_is_lazy_and_distinguishes_null_from_fault() {
    for (source, expected) in [
        ("null recover 9", Null),
        ("null ?? 9", I64(9)),
        ("0 / 0 recover 9", F64(9.0)),
        ("safe_div(8, 2, 0)", F64(4.0)),
        ("safe_div(8, 0, 0)", F64(0.0)),
        ("8 recover (1 % 0)", I64(8)),
        ("9223372036854775807 + 1 recover 3", I64(3)),
        ("[4, (1 % 0) recover 9, 6][1]", I64(9)),
        (r#"f"{(1 % 0) recover 7}""#, Str("7".into())),
    ] {
        assert_eq!(eval(&compile(source), &[]), expected, "{source}");
    }
    assert_eq!(
        compile("0 / 0 ?? 9").try_evaluate(&[], None, &mut EvalScratch::default()),
        Err(EvalError::InvalidNativeOperand)
    );
    reject(r#"("bad" + 1) recover 0"#);
    reject(r#"1 recover "bad""#);
}

#[test]
fn recovery_cannot_catch_scan_limits() {
    let expr = CompiledExpr::compile_native_expr_with_options(
        r#"filter_contains([{name: "hello"}], "name", "h") recover []"#,
        |_| Err(PathAccessError::InvalidPath),
        |_| None,
        NativeExprOptions {
            max_filter_items: 0,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        expr.try_evaluate(&[], None, &mut EvalScratch::default()),
        Err(EvalError::ListScanLimit)
    );
}

#[test]
fn scalar_or_patterns_accept_negative_units_and_reject_overlap() {
    assert_eq!(
        eval(
            &compile("match (-10px) { -10px | -20px => 1, _ => 2 }"),
            &[]
        ),
        I64(1)
    );
    assert_eq!(
        eval(&compile("match (true) { true | false => 1 }"), &[]),
        I64(1)
    );
    for source in [
        "match (true) { true => 1 }",
        "match (true) { true | true => 1, _ => 2 }",
        "match (-10px) { -10px | -20px => 1, -10px => 2, _ => 3 }",
        "match (5) { 1 | _ => 1 }",
    ] {
        reject(source);
    }
}

fn domain() -> NativeMatchDomain {
    NativeMatchDomain::Enum {
        name: "Reading".into(),
        nullable: true,
        cases: vec![
            NativeEnumCase {
                name: "Missing".into(),
                payload: None,
            },
            NativeEnumCase {
                name: "First".into(),
                payload: Some(NativeValueType::new(ValueKind::U64, false)),
            },
            NativeEnumCase {
                name: "Second".into(),
                payload: Some(NativeValueType::new(ValueKind::U64, false)),
            },
            NativeEnumCase {
                name: "Note".into(),
                payload: Some(NativeValueType::new(ValueKind::Str, false)),
            },
        ],
    }
}

fn compile_enum(source: &str) -> Result<CompiledExpr, fret_data::expr::ExprError> {
    CompiledExpr::compile_native_expr_with_match_domains(
        source,
        |path| match path {
            "reading" => Ok(PathAccess::whole(PathId(1))),
            "other" => Ok(PathAccess::whole(PathId(2))),
            _ => Err(PathAccessError::InvalidPath),
        },
        |_| None,
        Default::default(),
        |node| matches!(node.text().trim(), "reading" | "other").then(domain),
    )
}

fn variant(name: &str, value: UiValue) -> UiValue {
    Object(Arc::new([(name.into(), value)].into_iter().collect()))
}

#[test]
fn enum_match_binds_exact_payload_and_preserves_external_dependencies() {
    let expr = compile_enum("match (reading) { Reading::First(v) | Second(v) => v, Missing | Note(_) => 0u64, null => 0u64 }").unwrap();
    assert_eq!(expr.dependencies().collect::<Vec<_>>(), [PathId(1)]);
    assert_eq!(expr.static_kind(|_| None), Some(ValueKind::U64));
    for name in ["First", "Second"] {
        assert_eq!(
            eval(&expr, &[Null, variant(name, U64(u64::MAX))]),
            U64(u64::MAX)
        );
    }
    assert_eq!(eval(&expr, &[Null, Str("Missing".into())]), U64(0));
    assert_eq!(
        eval(&expr, &[Null, variant("Note", Str("hi".into()))]),
        U64(0)
    );
    assert_eq!(eval(&expr, &[Null, Null]), U64(0));
    assert_eq!(
        eval(
            &compile(r#"variant("First", 18446744073709551615u64)"#),
            &[]
        ),
        variant("First", U64(u64::MAX))
    );
}

#[test]
fn nested_enum_matches_keep_lexical_payload_bindings() {
    let expr = compile_enum(
        "match (reading) { First(v) => match (other) { First(w) => v + w, _ => v }, _ => 0u64 }",
    )
    .unwrap();
    assert_eq!(
        expr.dependencies().collect::<Vec<_>>(),
        [PathId(1), PathId(2)]
    );
    assert_eq!(
        eval(
            &expr,
            &[Null, variant("First", U64(5)), variant("First", U64(6))]
        ),
        U64(11)
    );
    assert_eq!(eval(&expr, &[Null, variant("First", U64(5)), Null]), U64(5));
    for source in [
        "match (reading) { First(v) => v }",
        "match (reading) { First(v) | Second(w) => v, _ => 0u64 }",
        "match (reading) { First(v) | Note(v) => v, _ => 0u64 }",
        "match (reading) { First => 1, _ => 0 }",
        "match (reading) { Missing(_) => 1, _ => 0 }",
        "match (reading) { Wrong::Missing => 1, _ => 0 }",
        "match (reading) { First(_) | First(_) => 1, _ => 0 }",
        "match (reading) { First(v) => v, Missing => v, _ => 0u64 }",
        "match (reading) { Missing => 0, First(_) => 0, Second(_) => 0, Note(_) => 0 }",
    ] {
        assert!(compile_enum(source).is_err(), "{source}");
    }
}

fn find_pattern(node: &SyntaxNode) -> Option<SyntaxNode> {
    if node.kind() == SyntaxKind::Pattern {
        return Some(node.clone());
    }
    node.children().find_map(|child| find_pattern(&child))
}

#[test]
fn structural_pattern_reports_matched_alternative_and_borrowed_payload() {
    let tree = fret_syntax::parse_expr("match (reading) { First(v) | Second(v) => v, _ => 0 }");
    assert!(tree.diagnostics().is_empty());
    let pattern =
        NativePattern::parse(&find_pattern(&tree.root()).unwrap(), Some(&domain())).unwrap();
    let value = variant("Second", U64(u64::MAX));
    let selected = pattern.select(&value).unwrap();
    assert_eq!(
        selected.alternative,
        &NativePatternCase::Variant {
            name: "Second".into(),
            payload: true
        }
    );
    assert_eq!(selected.payload, Some(&U64(u64::MAX)));
    assert_eq!(
        pattern.binding(),
        Some(("v", NativeValueType::new(ValueKind::U64, false)))
    );
    assert!(pattern.select(&Str("Second".into())).is_none());
    let tree = fret_syntax::parse_expr("match (-10px) { -10px => 0, _ => 1 }");
    let scalar = NativePattern::parse(&find_pattern(&tree.root()).unwrap(), None).unwrap();
    assert_eq!(
        scalar.alternatives(),
        &[NativePatternCase::Scalar(UiValue::Length(Length::Px(
            -10.0
        )))]
    );
}

#[test]
fn linked_literal_union_covers_each_value() {
    let compile = |source| {
        CompiledExpr::compile_native_expr_with_match_domains(
            source,
            |_| Ok(PathAccess::whole(PathId(1))),
            |_| None,
            Default::default(),
            |_| {
                Some(NativeMatchDomain::Literals {
                    values: vec![Str("on".into()), Str("off".into())],
                    nullable: true,
                })
            },
        )
    };
    let expr = compile(r#"match (mode) { "on" | "off" => 1, null => 0 }"#).unwrap();
    assert_eq!(eval(&expr, &[Null, Str("off".into())]), I64(1));
    assert!(compile(r#"match (mode) { "on" | "off" => 1 }"#).is_err());
    assert!(compile(r#"match (mode) { "typo" => 1, _ => 0 }"#).is_err());
}

#[test]
fn payload_values_support_record_projection_and_format_interpolation() {
    let expr = CompiledExpr::compile_native_expr_with_match_domains(
        r#"match (reading) { Consensus::Same(row) => f"{row.label}", Mixed => "mixed" }"#,
        |path| {
            assert_eq!(path, "reading");
            Ok(PathAccess::whole(PathId(1)))
        },
        |_| None,
        Default::default(),
        |_| {
            Some(NativeMatchDomain::Enum {
                name: "Consensus".into(),
                nullable: false,
                cases: vec![
                    NativeEnumCase {
                        name: "Same".into(),
                        payload: Some(NativeValueType::new(ValueKind::Object, false)),
                    },
                    NativeEnumCase {
                        name: "Mixed".into(),
                        payload: None,
                    },
                ],
            })
        },
    )
    .unwrap();
    assert_eq!(
        eval(
            &expr,
            &[Null, variant("Same", variant("label", Str("row".into())))]
        ),
        Str("row".into())
    );
    let expr = compile_enum(r#"match (reading) { First(v) => f"{v}", _ => "other" }"#).unwrap();
    assert_eq!(
        eval(&expr, &[Null, variant("First", U64(u64::MAX))]),
        Str(u64::MAX.to_string().into())
    );
}

#[test]
fn reference_output_reads_resolve_the_complete_path() {
    let expr = CompiledExpr::compile_native_expr_with_access("&form.valid", |path| {
        assert_eq!(path, "&form.valid");
        Ok(PathAccess::whole(PathId(1)))
    })
    .unwrap();
    assert_eq!(expr.dependencies().collect::<Vec<_>>(), [PathId(1)]);
    assert_eq!(
        eval(&expr, &[Null, UiValue::Bool(true)]),
        UiValue::Bool(true)
    );
}
