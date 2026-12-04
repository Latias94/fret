use std::{fmt::Write, sync::Arc};

use fret_core::{
    NodeKind, NodeStyle, UiTree,
    layout::{Direction, Length},
};
use fret_data::{
    DataStore, PathId, UiValue, ValueKind,
    expr::{CompiledExpr, EvalScratch, PathAccess, PathAccessError, VectorChannel},
    i18n::{L10nRequest, Localizer},
    parse_blueprint,
    patch::mount_blueprint,
};
use fret_render::Color;

fn path(name: &str) -> PathId {
    match name {
        "a" | "player.count" | "name" => PathId(1),
        "b" | "$env.safe-top" => PathId(2),
        "$color-500" => PathId(3),
        "$space.2" => PathId(4),
        "$2d::size" => PathId(5),
        "$space.lg" | "items" | "vector" => PathId(6),
        "$font.size-md" | "obj.flag" => PathId(7),
        "$design::palette.gray-500" | "$font.size-2xl" => PathId(8),
        _ => panic!("unexpected path {name}"),
    }
}

fn expression(source: &str) -> CompiledExpr {
    CompiledExpr::compile_expr(source, path).unwrap()
}

fn template(source: &str) -> CompiledExpr {
    CompiledExpr::compile_template(source, path).unwrap()
}

fn evaluate(expr: &CompiledExpr, values: &[UiValue]) -> UiValue {
    expr.evaluate(values, None, &mut EvalScratch::default(), None)
}

fn text(value: &str) -> UiValue {
    UiValue::Str(Arc::from(value))
}

#[test]
fn evaluates_rpn_with_static_dependencies_and_exact_numeric_equality() {
    use UiValue::{Bool, F64, I64, Null};

    assert_eq!(expression("$env.safe-top"), CompiledExpr::Direct(PathId(2)));
    let expr = expression("{ !(2 * a + a < b) && a != b ? clamp(max(a, 4), 1, 5) : round(b / 2) }");
    assert!(expr.dependencies().eq([PathId(1), PathId(2)]));
    assert_eq!(evaluate(&expr, &[Null, I64(2), I64(6)]), I64(4));
    assert_eq!(evaluate(&expr, &[Null, I64(2), I64(9)]), F64(5.0));
    for (source, expected) in [
        ("1 / 0", Null),
        ("9223372036854775807 + 1", Null),
        ("min(5, 3) % 2", I64(1)),
        ("12 - 4 - 3", I64(5)),
        ("true ? 1 : false ? 2 : 3", I64(1)),
        ("false || true && true ? (- .5e+1) : 3", F64(-5.0)),
        ("clamp(1, 9007199254740993, 9007199254740992)", Null),
        ("3 == 3.0", Bool(true)),
        ("9007199254740993 == 9007199254740992.0", Bool(false)),
        ("9223372036854775807 == 9223372036854775808.0", Bool(false)),
        ("-9223372036854775808 == -9223372036854775808.0", Bool(true)),
    ] {
        assert_eq!(evaluate(&expression(source), &[]), expected, "{source}");
    }
    let literal = CompiledExpr::literal(Bool(true));
    assert_eq!(literal.dependencies().count(), 0);
    assert_eq!(evaluate(&literal, &[]), Bool(true));
}

#[test]
fn distinguishes_expression_wrappers_from_template_text() {
    let values = [UiValue::Null, text("Ada")];
    for (source, expected) in [
        ("'{name}'", "'Ada'"),
        ("\"{name}\"", "\"Ada\""),
        (" {name} ", " Ada "),
        (" {name}{name} ", " AdaAda "),
        (" raw text ", " raw text "),
        ("{'a {literal}'}", "a {literal}"),
    ] {
        assert_eq!(evaluate(&template(source), &values), text(expected));
    }
    assert_eq!(template("{name}"), CompiledExpr::Direct(PathId(1)));
    assert_eq!(expression("  {name} \n"), CompiledExpr::Direct(PathId(1)));
    assert_eq!(evaluate(&expression("'{name}'"), &[]), text("{name}"));
    assert!(CompiledExpr::compile_expr("{name} {name}", path).is_err());
    assert!(CompiledExpr::compile_expr("hi {name}", |_| PathId(1)).is_err());
}

#[test]
fn accepts_digits_in_token_segments_without_changing_numeric_subtraction() {
    let expr = expression("{$color-500+$space.2 - a-1}");
    assert!(expr.dependencies().eq([PathId(3), PathId(4), PathId(1)]));
    use UiValue::{I64, Null};
    assert_eq!(
        evaluate(&expr, &[Null, I64(2), Null, I64(5), I64(1)]),
        I64(3)
    );
    assert_eq!(template("{$color-500}"), CompiledExpr::Direct(PathId(3)));
    assert_eq!(template("{$space.2}"), CompiledExpr::Direct(PathId(4)));
    assert_eq!(expression("$2d::size"), CompiledExpr::Direct(PathId(5)));
    assert_eq!(
        template("{$design::palette.gray-500}"),
        CompiledExpr::Direct(PathId(8))
    );
    assert_eq!(
        template("{$font.size-2xl}"),
        CompiledExpr::Direct(PathId(8))
    );
}

#[test]
fn subtracts_from_dotted_tokens_and_preserves_length_units() {
    use UiValue::{F64, Length as Measure, Null};

    let mut values = vec![Null; 8];
    values[6] = Measure(Length::Px(12.0));
    values[7] = Measure(Length::Px(6.0));
    assert_eq!(expression("$font.size-md"), CompiledExpr::Direct(PathId(7)));
    for (source, expected) in [
        ("{$space.lg -4}", Measure(Length::Px(8.0))),
        ("$space.lg- 2.5", Measure(Length::Px(9.5))),
        ("$space.lg + $font.size-md", Measure(Length::Px(18.0))),
        ("$space.lg / $font.size-md", F64(2.0)),
        ("$space.lg % $font.size-md", Measure(Length::Px(0.0))),
        ("$space.lg / 0", Null),
    ] {
        assert_eq!(evaluate(&expression(source), &values), expected, "{source}");
    }
    values[6] = Measure(Length::Rem(1.5));
    for (source, expected) in [
        ("$space.lg * 3", Measure(Length::Rem(4.5))),
        ("2 * $space.lg", Measure(Length::Rem(3.0))),
        ("-$space.lg / 3", Measure(Length::Rem(-0.5))),
        ("$space.lg + $font.size-md", Null),
        ("$space.lg - 4", Null),
    ] {
        assert_eq!(evaluate(&expression(source), &values), expected, "{source}");
    }
    values[6] = Measure(Length::Auto);
    assert_eq!(evaluate(&expression("$space.lg * 2"), &values), Null);
}

#[test]
fn interpolates_escaped_braces_and_decimal_formats() {
    let values = [UiValue::Null, UiValue::F64(1.375), UiValue::I64(i64::MAX)];
    for (source, expected) in [
        ("  {{name}}  ", "  {name}  "),
        ("{{{a:.2}}} / {b:.2}", "{1.38} / 9223372036854775807.00"),
        ("{a:.0}", "1"),
        ("{a > 0 ? a : 0:.3}", "1.375"),
        ("{null:.2} {{}}", " {}"),
    ] {
        assert_eq!(
            evaluate(&template(source), &values),
            text(expected),
            "{source}"
        );
    }
    assert_eq!(template("{{name}}").dependencies().count(), 0);
    for source in ["{{}", "{a:2}", "{a:.}", "{a:.999999999999}"] {
        assert!(
            CompiledExpr::compile_template(source, path).is_err(),
            "{source}"
        );
    }
}

#[test]
fn evaluates_utility_functions_and_null_truthiness() {
    use UiValue::{Bool, F64, I64, Length as Measure, Null};

    let values = [
        Null,
        UiValue::from(vec![I64(1), I64(2)]),
        Measure(Length::Percent(20.0)),
    ];
    for (source, expected) in [
        ("null ? 1 : 2", I64(2)),
        ("!null && !0 && !''", Bool(true)),
        ("null || 'present'", Bool(true)),
        ("null ?? null ?? 1", I64(1)),
        ("false ?? true", Bool(false)),
        ("0 ?? 1", I64(0)),
        ("'' ?? 'missing'", text("")),
        ("len('aé') + len(a)", I64(4)),
        ("len(null)", Null),
        ("abs(-17)", I64(17)),
        ("abs(-9223372036854775808)", Null),
        ("floor(-3.1) + ceil(1.1)", F64(-2.0)),
        ("lerp(1, 5, .25)", F64(2.0)),
        ("lerp(b, b * 2, .5)", Measure(Length::Percent(30.0))),
        ("pct(5 * 10) + b", Measure(Length::Percent(70.0))),
        ("px(-2.5) + 4", Measure(Length::Px(1.5))),
        ("px(1e40)", Null),
        ("pct(b)", Null),
        ("lower(trim('  CAFÉ\u{2003}'))", text("café")),
        ("contains(lower('CAFÉ'), 'fé')", Bool(true)),
        ("contains('CAFÉ', 'fé')", Bool(false)),
        ("contains('é', '')", Bool(true)),
        ("contains(a, '1')", Null),
        ("trim(null)", Null),
        (
            "alpha('#ff000080', .25)",
            UiValue::Color(Color::from_linear(1.0, 0.0, 0.0, 32.0 / 255.0)),
        ),
        (
            "mix('#ff000000', '#0000ff', .5)",
            UiValue::Color(Color::from_linear(0.0, 0.0, 1.0, 0.5)),
        ),
        ("alpha('invalid', .5)", Null),
    ] {
        assert_eq!(evaluate(&expression(source), &values), expected, "{source}");
    }
}

#[test]
fn color_functions_distinguish_relative_and_absolute_opacity() {
    let base = Color::from_linear(2.0, -0.25, 0.4, 0.4);
    let values = [UiValue::Null, UiValue::Color(base)];
    for (source, alpha) in [
        ("alpha(a, .5)", 0.2),
        ("alpha(a, 12)", 0.4),
        ("alpha(a, -.5)", 0.0),
        ("with_alpha(a, .5)", 0.5),
        ("with_alpha(a, 12)", 1.0),
        ("with_alpha(a, -.5)", 0.0),
    ] {
        let expr = expression(source);
        assert_eq!(
            expr.static_kind(|_| Some(ValueKind::Color)),
            Some(ValueKind::Color)
        );
        assert_eq!(
            evaluate(&expr, &values),
            UiValue::Color(Color { a: alpha, ..base }),
            "{source}"
        );
    }
}

#[test]
fn mix_interpolates_premultiplied_oklab_and_canonicalizes_zero_alpha() {
    let mixed = |source| evaluate(&expression(source), &[]).as_color().unwrap();
    assert_eq!(
        mixed("mix(rgba(255, 0, 0, 0.0), rgba(0, 0, 255, 1.0), 0.5)"),
        Color::from_linear(0.0, 0.0, 1.0, 0.5),
    );
    assert_eq!(
        mixed("mix('#ff000000', '#0000ff00', .4)"),
        Color::TRANSPARENT
    );
    assert_eq!(mixed("mix('#ff000000', '#0000ff', -1)"), Color::TRANSPARENT);
    assert_eq!(
        mixed("mix('#ff000000', '#0000ff', 4)"),
        Color::from_srgb8(0, 0, 255, 255)
    );
    for (actual, expected) in mixed("mix('#ff0000', '#0000ff', .5)")
        .to_array()
        .into_iter()
        .zip([0.263734, 0.086572, 0.362824, 1.0])
    {
        assert!((actual - expected).abs() < 1e-5);
    }
    let opaque = mixed("mix('#ff0000', '#0000ff', .75)");
    assert_eq!(
        mixed("mix(rgba(255, 0, 0, .25), rgba(0, 0, 255, .75), .5)"),
        Color { a: 0.5, ..opaque },
    );
    let signed_hdr = [
        UiValue::Null,
        UiValue::Color(Color::from_linear(-3.0, 2.0, 0.0, 0.5)),
        UiValue::Color(Color::from_linear(-24.0, 16.0, 0.0, 1.0)),
    ];
    let hdr = evaluate(&expression("mix(a, b, .5)"), &signed_hdr)
        .as_color()
        .unwrap();
    let scale = (5.0_f32 / 3.0).powi(3);
    for (actual, expected) in hdr
        .to_array()
        .into_iter()
        .zip([-3.0 * scale, 2.0 * scale, 0.0, 0.75])
    {
        assert!((actual - expected).abs() < 1e-5);
    }
}

#[test]
fn lightness_changes_preserve_alpha_and_gamut_map_sdr_and_hdr() {
    let change = |source, base| {
        evaluate(&expression(source), &[UiValue::Null, UiValue::Color(base)])
            .as_color()
            .unwrap()
    };
    let gray = Color::from_linear(0.125, 0.125, 0.125, 0.3);
    for (source, expected) in [("lighten(a, .1)", 0.216), ("darken(a, .1)", 0.064)] {
        let color = change(source, gray);
        assert_eq!(color.a, gray.a);
        for channel in [color.r, color.g, color.b] {
            assert!((channel - expected).abs() < 1e-6);
        }
    }
    assert_eq!(change("lighten(a, -2)", gray), gray);
    assert_eq!(
        change("darken(a, 2)", gray),
        Color {
            a: gray.a,
            ..Color::BLACK
        }
    );
    let red = Color::from_linear(1.0, 0.0, 0.0, 0.2);
    let light_red = change("lighten(a, .15)", red);
    assert_eq!(light_red.a, red.a);
    assert!((0.999..=1.0).contains(&light_red.r));
    assert!(light_red.r > light_red.g && light_red.g > light_red.b && light_red.b > 0.0);
    let dark_red = change("darken(a, .15)", red);
    assert!(dark_red.r < red.r && dark_red.r > dark_red.g && dark_red.r > dark_red.b);
    assert!(dark_red.g >= 0.0 && dark_red.b >= 0.0);

    let hdr = Color::from_linear(4.0, 1.0, -0.5, 0.75);
    for source in ["lighten(a, .05)", "darken(a, .05)"] {
        let color = change(source, hdr);
        assert_eq!(color.a, hdr.a);
        assert!(
            [color.r, color.g, color.b]
                .into_iter()
                .all(|channel| (0.0..=4.0).contains(&channel))
        );
        assert!(color.r > 1.0 && color.r > color.g && color.g > color.b);
    }
}

#[test]
fn color_functions_reject_nonfinite_parameters() {
    for amount in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let values = [UiValue::Null, UiValue::F64(amount)];
        for source in [
            "alpha('#ff0000', a)",
            "with_alpha('#ff0000', a)",
            "mix('#ff0000', '#0000ff', a)",
            "lighten('#ff0000', a)",
            "darken('#ff0000', a)",
        ] {
            assert_eq!(
                evaluate(&expression(source), &values),
                UiValue::Null,
                "{source} with {amount}"
            );
        }
    }
}

#[test]
fn infers_arithmetic_and_nested_branch_result_kinds() {
    use ValueKind::{Bool, F64, I64, Length, Str};

    let kind = |path| match path {
        PathId(1) => Some(I64),
        PathId(2) => Some(F64),
        _ => None,
    };
    for (source, expected) in [
        ("a * 2 + clamp(a, 0, 10)", Some(I64)),
        ("a / 2", Some(F64)),
        ("a + b", Some(F64)),
        ("floor(b) + 1", Some(F64)),
        ("lerp(a, a, b)", Some(F64)),
        ("px(a) * b", Some(Length)),
        ("px(a) / px(b)", Some(F64)),
        ("a ? 2 : (b ? 3 : 4)", Some(I64)),
        ("(a ? 2 : 0) * (b ? 1.0 : 2.0)", Some(F64)),
        ("!a || b && a", Some(Bool)),
        ("null ?? (a ? 'yes' : 'no')", Some(Str)),
        ("(a ?? 0) * 2", Some(I64)),
        ("a ? 2 : 3.0", None),
        ("a ? 2 : items", None),
    ] {
        assert_eq!(expression(source).static_kind(kind), expected, "{source}");
    }
}

#[test]
fn mixed_unsigned_arithmetic_requires_exact_float_conversion() {
    use fret_data::expr::EvalError;
    let expr = expression("a + 0.5");
    assert_eq!(
        expr.static_kind(|_| Some(ValueKind::U64)),
        Some(ValueKind::F64)
    );
    let eval = |number| {
        expr.try_evaluate(
            &[UiValue::Null, UiValue::U64(number)],
            None,
            &mut EvalScratch::default(),
        )
    };
    assert_eq!(eval(5), Ok(UiValue::F64(5.5)));
    assert_eq!(eval(u64::MAX), Err(EvalError::InexactUnsigned));
}

#[test]
fn static_param_validation_uses_arithmetic_and_branch_inference() {
    for value in ["count / 2", "count > 0 ? count + 0.5 : count * 1.0"] {
        let source = format!(
            r#"
@fret(1)

extern count: Int = "count"
template Meter {{
    param value: Int = 0
    text {{
        value: value
    }}
}}
template Main {{
    Meter(value: {value})
}}
            "#
        );
        let error = parse_blueprint(&source).unwrap().compile(&[]).unwrap_err();
        assert!(
            error
                .message
                .contains("argument `value` requires `int`, got `float`"),
            "{error:?}"
        );
    }
}

#[test]
fn indexes_and_projects_before_prefix_operators() {
    use UiValue::{Bool, F64, I64, Null, Vec2, Vec4};

    let mut values = vec![Null; 8];
    values[1] = I64(1);
    values[6] = UiValue::from(vec![
        I64(7),
        Vec4([1.0, 2.0, 3.0, 4.0]),
        UiValue::from(vec![I64(9)]),
    ]);
    values[7] = Bool(true);
    for (source, expected) in [
        ("-items[0]", I64(-7)),
        ("-items[a].w", F64(-4.0)),
        ("(items)[4 / 2][0]", I64(9)),
        ("items[-1]", Null),
        ("items[.5]", Null),
        ("items[3]", Null),
        ("!obj.flag", Bool(false)),
    ] {
        assert_eq!(evaluate(&expression(source), &values), expected, "{source}");
    }
    values[6] = Vec4([1.0, 2.0, 3.0, 4.0]);
    let vector = |source, kind| {
        CompiledExpr::compile_expr_with_access(source, |name| {
            PathAccess::resolve(name, |field| (field == "vector").then_some(kind))
                .map(|access| access.map_base(path))
        })
        .unwrap()
    };
    let sum = vector("vector.x + vector.y + vector.z + vector.w", ValueKind::Vec4);
    assert_eq!(evaluate(&sum, &values), F64(10.0));
    values[6] = Vec2([1.0, 2.0]);
    assert_eq!(evaluate(&expression("vector[1]"), &values), F64(2.0));
    assert_eq!(evaluate(&expression("(vector).z"), &values), Null);
    let flat = |name: &str| {
        assert_eq!(name, "vector.x");
        PathId(1)
    };
    let flat = CompiledExpr::compile_expr("vector.x", flat).unwrap();
    assert_eq!(flat.path_access(), Some(PathAccess::whole(PathId(1))));
}

#[test]
fn declared_flat_key_wins_and_bracket_selects_the_vector_channel() {
    use UiValue::{F64, I64, Null, Vec3};
    use VectorChannel::{X, Y};

    let kind = |name: &str| match name {
        "transform.pos" => Some(ValueKind::Vec3),
        "transform.pos.x" => Some(ValueKind::I64),
        "items" => Some(ValueKind::List),
        _ => None,
    };
    let resolve = |name: &str| {
        PathAccess::resolve(name, kind).map(|access| {
            access.map_base(|base| match base {
                "transform.pos" => PathId(1),
                "transform.pos.x" => PathId(2),
                "items" => PathId(3),
                _ => panic!("unexpected base path {base}"),
            })
        })
    };
    let values = [Null, Vec3([1.0, 2.0, 3.0]), I64(99), vec![I64(7)].into()];

    for (source, base, channel, value, value_kind) in [
        ("transform.pos.x", PathId(2), None, I64(99), ValueKind::I64),
        (
            "{transform.pos [ 0 ]}",
            PathId(1),
            Some(X),
            F64(1.0),
            ValueKind::F64,
        ),
        (
            "transform.pos.y",
            PathId(1),
            Some(Y),
            F64(2.0),
            ValueKind::F64,
        ),
    ] {
        let expr = CompiledExpr::compile_expr_with_access(source, resolve).unwrap();
        let access = PathAccess { base, channel };
        assert_eq!(expr.path_access(), Some(access), "{source}");
        assert_eq!(expr, CompiledExpr::from_path_access(access));
        assert!(expr.dependencies().eq([base]), "{source}");
        assert_eq!(evaluate(&expr, &values), value, "{source}");
        assert_eq!(
            expr.static_kind(|path| (path == PathId(2)).then_some(ValueKind::I64)),
            Some(value_kind),
            "{source}"
        );
        assert_eq!(resolve(source).unwrap(), access);
    }

    let template = CompiledExpr::compile_template_with_access(
        "{transform.pos[0] + transform.pos.y}:{transform.pos.x}:{items[0]}",
        resolve,
    )
    .unwrap();
    assert!(
        template
            .dependencies()
            .eq([PathId(1), PathId(2), PathId(3)])
    );
    assert_eq!(evaluate(&template, &values), text("3:99:7"));
    assert_eq!(template.path_access(), None);
    let access_x = PathAccess {
        base: PathId(1),
        channel: Some(X),
    };
    let access_y = PathAccess {
        base: PathId(1),
        channel: Some(Y),
    };
    let flat = PathAccess::whole(PathId(2));
    assert!(
        template
            .path_accesses()
            .eq([access_x, access_y, flat, PathAccess::whole(PathId(3))])
    );
    let localized = CompiledExpr::compile_expr_with_access(
        "t('outer', label=t('inner', value=transform.pos[0]), plural=transform.pos.y, fallback=transform.pos.x)",
        resolve,
    )
    .unwrap();
    assert!(
        localized
            .path_accesses()
            .filter(|path| path.base != PathId::LOCALE_REV)
            .eq([access_x, access_y, flat])
    );
    assert!(
        localized
            .dependencies()
            .eq([PathId::LOCALE_REV, PathId(1), PathId(2)])
    );
    for source in ["transform.pos.w", "transform.pos[3]", "transform.pos[-1]"] {
        assert_eq!(
            PathAccess::resolve(source, kind),
            Err(PathAccessError::ChannelOutOfRange)
        );
        assert!(CompiledExpr::compile_expr_with_access(source, resolve).is_err());
    }
    assert_eq!(
        PathAccess::resolve("items[0]", kind),
        Err(PathAccessError::NotVector)
    );
    assert_eq!(
        PathAccess::resolve("transform.pos[1 + 1]", kind),
        Err(PathAccessError::InvalidPath)
    );
    assert_eq!(
        PathAccess::resolve("{null}", kind),
        Err(PathAccessError::InvalidPath)
    );
    assert_eq!(
        PathAccess::resolve("transform.pos.y", |name| {
            if name == "transform.pos.y" {
                Some(ValueKind::Null)
            } else {
                kind(name)
            }
        }),
        Ok(PathAccess::whole("transform.pos.y"))
    );
}

#[test]
fn vector_channel_merge_keeps_the_other_components_from_the_current_value() {
    use UiValue::{F64, I64, Vec2, Vec3, Vec4};
    use VectorChannel::{W, Y};

    let at_begin = Vec3([1.0, 2.0, 3.0]);
    let original_y = Y.project(&at_begin).unwrap();
    let latest = Vec3([99.0, 20.0, 3.0]);
    assert_eq!(Y.merge(&latest, &original_y), Some(Vec3([99.0, 2.0, 3.0])));
    assert_eq!(
        W.merge(&Vec4([1.0, 2.0, 3.0, 4.0]), &I64(5)),
        Some(Vec4([1.0, 2.0, 3.0, 5.0]))
    );
    assert_eq!(W.merge(&Vec2([1.0, 2.0]), &I64(3)), None);
    assert_eq!(Y.merge(&latest, &F64(f64::MAX)), None);
    assert_eq!(Y.merge(&latest, &text("3")), None);
    assert_eq!(Y.project(&Vec2([1.0, f32::NAN])), None);
}

#[test]
fn resolves_has_slot_through_the_static_path_resolver() {
    let resolve = |name: &str| {
        assert_eq!(name, "@slot:footer");
        PathId(1)
    };
    let expr =
        CompiledExpr::compile_expr("has_slot('footer') ? 'filled' : 'empty'", resolve).unwrap();
    assert!(expr.dependencies().eq([PathId(1)]));
    assert_eq!(
        evaluate(&expr, &[UiValue::Null, UiValue::Bool(true)]),
        text("filled")
    );
    assert_eq!(
        evaluate(&expr, &[UiValue::Null, UiValue::Bool(false)]),
        text("empty")
    );
    for source in ["has_slot(a)", "has_slot('')", "has_slot('footer', 'aside')"] {
        assert!(
            CompiledExpr::compile_expr(source, |_| PathId(1)).is_err(),
            "{source}"
        );
    }
}

#[test]
fn reports_source_byte_offsets() {
    for (source, offset) in [("é {a + }", 8), ("{a", 2), ("a }", 2)] {
        let error = CompiledExpr::compile_template(source, path).unwrap_err();
        assert_eq!(error.offset, offset, "{source}");
    }
    for (source, offset) in [("round(,)", 6), ("  {a} \nmore", 7), ("t(\"\")", 2)] {
        let error = CompiledExpr::compile_expr(source, path).unwrap_err();
        assert_eq!(error.offset, offset, "{source}");
    }
}

struct Messages;

impl Localizer for Messages {
    fn revision(&self) -> u64 {
        1
    }

    fn locale(&self) -> &str {
        "en"
    }

    fn direction(&self) -> Direction {
        Direction::Ltr
    }

    fn format(&self, req: &L10nRequest<'_>, out: &mut String) -> bool {
        assert!(out.is_empty());
        assert_eq!((req.key, req.attr), ("inv.items", Some("short")));
        let mut args = req.args();
        let Some(("count", UiValue::I64(count))) = args.next() else {
            out.push_str("partial format");
            return false;
        };
        assert_eq!(args.next(), Some(("alias", &UiValue::I64(*count))));
        assert_eq!(args.next(), None);
        write!(out, "{count} items").is_ok()
    }
}

#[test]
fn localizes_template_segments_and_reuses_stable_formatting() {
    let mut expr = template("It's {a+b}, {a}, {t('inv.items', count=b, attr='short', alias=b)}");
    assert!(
        expr.dependencies()
            .eq([PathId(1), PathId(2), PathId::LOCALE_REV])
    );
    expr.set_fallback(Some("no items"));
    let mut scratch = EvalScratch::default();
    let values = [UiValue::Null, UiValue::I64(2), UiValue::I64(5)];
    let previous = text("It's 7, 2, 5 items");
    let next = expr.evaluate(&values, Some(&Messages), &mut scratch, Some(&previous));
    let (UiValue::Str(previous), UiValue::Str(next)) = (previous, next) else {
        panic!("expected interpolated text");
    };
    assert!(Arc::ptr_eq(&previous, &next));
    assert_eq!(evaluate(&expr, &values), text("It's 7, 2, no items"));
    assert_eq!(
        expr.evaluate(&[], Some(&Messages), &mut scratch, None),
        text("It's , , no items")
    );
    expr.set_fallback(None);
    assert_eq!(evaluate(&expr, &values), text("It's 7, 2, inv.items"));
}

#[test]
fn localization_metadata_and_plural_use_static_dependencies_and_lazy_fallback() {
    struct Counts;

    impl Localizer for Counts {
        fn revision(&self) -> u64 {
            1
        }
        fn locale(&self) -> &str {
            "en"
        }
        fn direction(&self) -> Direction {
            Direction::Ltr
        }

        fn format(&self, req: &L10nRequest<'_>, out: &mut String) -> bool {
            assert_eq!((req.key, req.attr), ("items", Some("short")));
            assert_eq!(
                (req.domain, req.context),
                (Some("inventory"), Some("toolbar"))
            );
            assert_eq!(req.plural, Some(&UiValue::I64(9_007_199_254_740_993)));
            assert!(req.args().eq([("label", &text("Apples"))]));
            out.push_str("localized");
            true
        }
    }

    let expr = expression(
        "t('items', domain='inventory', context='toolbar', attr='short', label=b, plural=a+1, fallback=t('backup'))",
    );
    assert!(
        expr.dependencies()
            .eq([PathId::LOCALE_REV, PathId(2), PathId(1)])
    );
    assert_eq!(expr.static_kind(|_| None), Some(ValueKind::Str));
    let values = [
        UiValue::Null,
        UiValue::I64(9_007_199_254_740_992),
        text("Apples"),
    ];
    let mut scratch = EvalScratch::default();
    assert_eq!(
        expr.evaluate(&values, Some(&Counts), &mut scratch, None),
        text("localized")
    );
    for source in [
        "t('items', plural='invalid', fallback='offline')",
        "t('items', plural=a, fallback='offline')",
    ] {
        assert_eq!(
            expression(source).evaluate(&[], Some(&Counts), &mut scratch, None),
            text("offline")
        );
    }
    for source in [
        "t('items', domain='')",
        "t('items', context=b)",
        "t('items', domain='x', domain='y')",
        "t('items', context='x', context='y')",
        "t('items', plural=a, plural=b)",
    ] {
        assert!(
            CompiledExpr::compile_expr(source, path).is_err(),
            "{source}"
        );
    }
    assert_eq!(
        CompiledExpr::localize_literal("items"),
        expression("t('items')")
    );
}

struct BoundMessages;

impl Localizer for BoundMessages {
    fn revision(&self) -> u64 {
        1
    }

    fn locale(&self) -> &str {
        "en"
    }

    fn direction(&self) -> Direction {
        Direction::Ltr
    }

    fn format(&self, req: &L10nRequest<'_>, out: &mut String) -> bool {
        assert!(out.is_empty());
        let mut args = req.args();
        match req.key {
            "inner" => {
                let Some(("count", UiValue::I64(count))) = args.next() else {
                    panic!("expected a bound count");
                };
                write!(out, "{count} items").unwrap();
            }
            "outer" => {
                assert_eq!(req.domain, Some("test"));
                let arguments = args.by_ref().collect::<Vec<_>>();
                let [
                    ("number", UiValue::I64(count)),
                    ("title", UiValue::Str(title)),
                    ("message", UiValue::Str(message)),
                    ("name", UiValue::Str(name)),
                    ("missing", UiValue::Null),
                    ("plural", UiValue::I64(plural)),
                ] = arguments.as_slice()
                else {
                    panic!("unexpected localization arguments: {arguments:?}");
                };
                assert_eq!(*plural, count + 1);
                write!(out, "{name}: {count}, {title}, {message}").unwrap();
            }
            key => panic!("unexpected message key {key}"),
        }
        true
    }
}

#[test]
fn localizes_nested_expressions_and_only_evaluates_the_chosen_fallback() {
    let mut expr = template(
        "<{t('outer', label = t('inner', count = a + 2), fallback = t('backup', fallback=b))}>",
    );
    expr.set_fallback(Some("node fallback"));
    assert!(
        expr.dependencies()
            .eq([PathId::LOCALE_REV, PathId(1), PathId(2)])
    );
    let values = [UiValue::Null, UiValue::I64(5), text("offline")];
    let mut scratch = EvalScratch::default();
    assert_eq!(
        expr.evaluate(&values, Some(&NestedMessages), &mut scratch, None),
        text("<outer: 7 items>")
    );
    assert_eq!(
        expr.evaluate(&values, None, &mut scratch, None),
        text("<offline>")
    );
    let missing = expression("t('missing', fallback = t('inner', count = a))");
    assert_eq!(
        missing.evaluate(&values, Some(&NestedMessages), &mut scratch, None),
        text("5 items")
    );
}

struct NestedMessages;

impl Localizer for NestedMessages {
    fn revision(&self) -> u64 {
        1
    }

    fn locale(&self) -> &str {
        "en"
    }

    fn direction(&self) -> Direction {
        Direction::Ltr
    }

    fn format(&self, req: &L10nRequest<'_>, out: &mut String) -> bool {
        assert!(out.is_empty());
        match req.key {
            "outer" => {
                let [("label", UiValue::Str(label))] = req.args().collect::<Vec<_>>().as_slice()
                else {
                    panic!("expected a localized label");
                };
                write!(out, "outer: {label}").unwrap();
            }
            "inner" => {
                let Some(("count", UiValue::I64(count))) = req.args().next() else {
                    panic!("expected a numeric count");
                };
                write!(out, "{count} items").unwrap();
            }
            "missing" => {
                out.push_str("partial message");
                return false;
            }
            key => panic!("unexpected message key: {key}"),
        }
        true
    }
}

#[test]
fn skips_unselected_operands_but_keeps_static_dependencies() {
    use UiValue::{Bool, I64, Null};

    let values = [Null, I64(7)];
    let mut scratch = EvalScratch::default();
    for (source, expected) in [
        ("false && t('unreachable')", Bool(false)),
        ("true || t('unreachable')", Bool(true)),
        ("null ? t('unreachable') : a", I64(7)),
        ("a ?? t('unreachable')", I64(7)),
        ("(false || a) && (null ?? true)", Bool(true)),
        ("null ?? t('inner', count = a)", text("7 items")),
    ] {
        let expr = expression(source);
        assert_eq!(
            expr.evaluate(&values, Some(&NestedMessages), &mut scratch, None),
            expected,
            "{source}"
        );
    }
    let expr = expression("a ?? t('unreachable', label = b)");
    assert!(
        expr.dependencies()
            .eq([PathId(1), PathId::LOCALE_REV, PathId(2)])
    );
}

#[test]
fn substitutes_compiled_arguments_in_formats_stack_ops_and_localizations() {
    let source = r#"
        @fret(1)

        template Card {
            param n: Int
            param title: String
            param message: String
            param info: Value
            text {
                value: f"[{t("outer", domain: "test", args: {number: n, title: title, message: message, name: info.profile.name, missing: info.missing, plural: n + 1})}]"
            }
            text {
                value: title == "item 3" ? message : info.profile.name
            }
        }
        template Main {
            Card(n: count + 2, title: f"item {count}", message: t("inner", args: {count: count}), info: player)
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let count = store.path("count");
    let player = store.path("player");
    let _ = store.set(count, UiValue::I64(3));
    let _ = store.set(
        player,
        UiValue::Object(Arc::new(
            [(
                "profile".into(),
                UiValue::Object(Arc::new([("name".into(), text("Ada"))].into())),
            )]
            .into(),
        )),
    );
    store.set_localizer(Some(Box::new(BoundMessages)));
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let [translated, conditional] = tree.children(mounted.root()) else {
        panic!("expected two text nodes");
    };
    let (translated, conditional) = (*translated, *conditional);
    assert_eq!(
        tree.kind(translated),
        Some(&NodeKind::Text("[Ada: 5, item 3, 3 items]".into()))
    );
    assert_eq!(
        tree.kind(conditional),
        Some(&NodeKind::Text("3 items".into()))
    );
    let _ = store.set(count, UiValue::I64(4));
    let stats = mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!((stats.bindings_evaluated, stats.bindings_patched), (2, 2));
    assert_eq!(
        tree.kind(translated),
        Some(&NodeKind::Text("[Ada: 6, item 4, 4 items]".into()))
    );
    assert_eq!(tree.kind(conditional), Some(&NodeKind::Text("Ada".into())));
    assert!(store.find_path("info.profile.name").is_none());
}

#[test]
fn substituted_row_keys_select_only_two_bindings_with_dynamic_branches() {
    let source = r#"
        @fret(1)

        template Item {
            param row_id: RowKey
            param bright: Number
            param dim: Number
            box {
                opacity: selected == row_id ? bright : dim
            }
        }
        template Main {
            for row in (rows) key (row.self) {
                Item(row_id: row, bright: on, dim: off + 0.125)
            }
        }
    "#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let selected = store.path("selected");
    let rows = store.path("rows");
    let on = store.path("on");
    let off = store.path("off");
    let _ = store.set(selected, UiValue::I64(1));
    let _ = store.set(
        rows,
        UiValue::List(Arc::from((1..=4).map(UiValue::I64).collect::<Vec<_>>())),
    );
    let _ = store.set(on, UiValue::F64(1.0));
    let _ = store.set(off, UiValue::F64(0.125));
    let mut mounted = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let first = tree.children(mounted.root())[0];
    let second = tree.children(mounted.root())[1];
    assert_eq!(tree.style(first).unwrap().opacity, 1.0);
    assert_eq!(tree.style(second).unwrap().opacity, 0.25);
    let _ = store.set(selected, UiValue::F64(2.0));
    assert_eq!(
        mounted
            .flush(&mut tree, &mut store)
            .unwrap()
            .bindings_evaluated,
        2
    );
    assert_eq!(tree.style(first).unwrap().opacity, 0.25);
    assert_eq!(tree.style(second).unwrap().opacity, 1.0);
    let _ = store.set(off, UiValue::F64(0.375));
    assert_eq!(
        mounted
            .flush(&mut tree, &mut store)
            .unwrap()
            .bindings_evaluated,
        4
    );
    assert_eq!(tree.style(first).unwrap().opacity, 0.5);
}

#[test]
fn ten_thousand_row_selector_dirties_only_the_previous_and_next_row() {
    const ROW_COUNT: usize = 10_000;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let selected = store.key::<i64>("selected");
    let highlight = store.key::<Color>("highlight");
    let fill = store.key::<Color>("fill");
    let _ = store.set_typed(highlight, Color::WHITE);
    let _ = store.set_typed(fill, Color::BLACK);
    let _ = store.set_typed(selected, 11);
    let rows: Vec<_> = (0..ROW_COUNT)
        .map(|index| {
            let row = tree.spawn(NodeKind::Box, NodeStyle::default());
            let expr = CompiledExpr::compile_expr(
                &format!("selected == {index} ? highlight : fill"),
                |name| match name {
                    "selected" => selected.id(),
                    "highlight" => highlight.id(),
                    "fill" => fill.id(),
                    _ => panic!("unexpected selector path: {name}"),
                },
            )
            .unwrap();
            store.replace_bindings(&tree, row, [("background".into(), Arc::new(expr), None)]);
            row
        })
        .collect();
    assert_eq!(store.flush(&mut tree).bindings_evaluated, ROW_COUNT);
    tree.clear_dirty();
    let _ = store.set_typed(selected, 12);
    let stats = store.flush(&mut tree);
    assert_eq!((stats.bindings_evaluated, stats.bindings_patched), (2, 2));
    assert_eq!(tree.dirty_nodes().len(), 2);
    assert!(tree.dirty_nodes().contains(&rows[11]));
    assert!(tree.dirty_nodes().contains(&rows[12]));
    assert_eq!(tree.style(rows[11]).unwrap().background, Color::BLACK);
    assert_eq!(tree.style(rows[12]).unwrap().background, Color::WHITE);
}

#[test]
fn unsigned_arithmetic_and_comparison_preserve_adjacent_large_values() {
    let values = [
        UiValue::Null,
        UiValue::U64(u64::MAX),
        UiValue::U64(u64::MAX - 1),
    ];
    for (source, expected) in [
        ("a == b", UiValue::Bool(false)),
        ("a > b", UiValue::Bool(true)),
        ("a - b", UiValue::U64(1)),
        ("a + 1", UiValue::Null),
        ("b + 1", UiValue::U64(u64::MAX)),
        ("a == -1", UiValue::Bool(false)),
        ("a - b == 1", UiValue::Bool(true)),
        ("a > 9223372036854775808", UiValue::Bool(true)),
    ] {
        assert_eq!(evaluate(&expression(source), &values), expected, "{source}");
    }
}
