#![cfg(feature = "source")]

mod support;

use fret_core::{
    UiTree,
    layout::{AxisSizing, Length},
};
use fret_data::{DataStore, UiValue, expr::VectorChannel, parse_blueprint, patch::mount_blueprint};
use fret_render::Color;
use support::{evaluate, output_blueprint};

#[test]
fn scalar_arithmetic_and_lazy_operators_run_in_the_mounted_vm() {
    for (expression, ty, expected) in [
        ("min(5, 3) % 2", "Int", 1.into()),
        ("12 - 4 - 3", "Int", 5.into()),
        ("clamp(1, max(2, 4), 5)", "Int", 4.into()),
        ("true ? 1 : false ? 2 : 3", "Int", 1.into()),
        (
            "false || true && true ? -5.0 : 3.0",
            "Number",
            (-5.0).into(),
        ),
        ("abs(-17)", "Int", 17.into()),
        ("lerp(1.0, 5.0, 0.25)", "Number", 2.0.into()),
        ("true || (1.0 / 0.0 > 0.0)", "Bool", true.into()),
        ("false && (1.0 / 0.0 > 0.0)", "Bool", false.into()),
        ("null ?? 9", "Int", 9.into()),
    ] {
        assert_eq!(evaluate("", ty, expression), expected, "{expression}");
    }
    for (expression, ty) in [
        ("1.0 / 0.0", "Number"),
        ("9223372036854775807 + 1", "Int"),
        ("abs(-9223372036854775808)", "Int"),
    ] {
        assert_eq!(evaluate("", ty, expression), UiValue::Null, "{expression}");
    }
    for expression in ["null ? 1 : 2", "!0", r#"false || "present""#] {
        assert!(
            output_blueprint("", "Int", expression).is_err(),
            "{expression}"
        );
    }
}

#[test]
fn explicit_format_strings_preserve_utf8_whitespace_escapes_and_precision() {
    let declarations = r#"const name: String = "Adá"
const number: Number = 1.375
const limit: u64 = 18446744073709551615u64"#;
    for (expression, expected) in [
        (r#"" {name} ""#, " {name} "),
        (r#"f"'{name}'""#, "'Adá'"),
        (r#"f" {name}{name} ""#, " AdáAdá "),
        (r#"f"  {{name}}  ""#, "  {name}  "),
        (r#"f"{number:.2} / {limit}""#, "1.38 / 18446744073709551615"),
        (r#"f"{number > 0.0 ? number : 0.0:.3}""#, "1.375"),
    ] {
        assert_eq!(
            evaluate(declarations, "String", expression).as_str(),
            Some(expected),
            "{expression}"
        );
    }
    for expression in [
        r#"f"{name:.2}""#,
        r#"f"{limit:.2}""#,
        r#"f"{number:.}""#,
        r#"f"{null}""#,
    ] {
        assert!(
            output_blueprint(declarations, "String", expression).is_err(),
            "{expression}"
        );
    }
}

#[test]
fn token_reads_preserve_units_and_do_not_absorb_subtraction() {
    let prelude = r#"tokens Scales as scales {
    base2: Int = 12
    "2" : Int = 3
    width2: Length = 12px
    small: Length = 6px
}"#;
    assert_eq!(evaluate(prelude, "Int", "$scales.base2 - 2"), 10.into());
    for (expression, expected) in [
        ("$scales.width2 - 4px", 8.0),
        ("$scales.width2 + $scales.small", 18.0),
        ("$scales.width2 * 3", 36.0),
        ("-$scales.small / 3", -2.0),
    ] {
        let source = format!(
            "@fret(1)\n{prelude}\nexport component Main() {{ frame &probe(w: {expression}) }}"
        );
        let mut tree = UiTree::new();
        let mount = mount_blueprint(
            &mut tree,
            &mut DataStore::new(),
            parse_blueprint(&source).unwrap(),
            "Main",
            None,
        )
        .unwrap();
        let style = tree.style(mount.named_node("probe").unwrap()).unwrap();
        assert_eq!(
            style.w,
            Some(AxisSizing::Fixed(Length::Px(expected))),
            "{expression}"
        );
    }
    assert_eq!(
        evaluate(prelude, "Number", "$scales.width2 / $scales.small"),
        2.0.into()
    );
    assert!(output_blueprint(prelude, "Length", "$scales.width2 - 4").is_err());
}

#[test]
fn color_operations_use_absolute_alpha_and_premultiplied_interpolation() {
    for (expression, expected) in [
        (
            "with_alpha(linear_rgba(2.0, 0.0, 0.5, 0.4), 0.5)",
            Color::from_linear(2.0, 0.0, 0.5, 0.5),
        ),
        ("with_alpha(#ff0000, -0.5)", Color::TRANSPARENT),
        (
            "mix_color(#ff000000, #0000ff, 0.5)",
            Color::from_linear(0.0, 0.0, 1.0, 0.5),
        ),
        (
            "mix_color(#ff0000, #0000ff, 0.5)",
            Color::from_linear(0.5, 0.0, 0.5, 1.0),
        ),
        ("with_alpha(#ff0000, 1.0 / 0.0)", Color::TRANSPARENT),
    ] {
        let source =
            format!("@fret(1)\nexport component Main() {{ frame &probe(bg: {expression}) }}");
        let mut tree = UiTree::new();
        let mount = mount_blueprint(
            &mut tree,
            &mut DataStore::new(),
            parse_blueprint(&source).unwrap(),
            "Main",
            None,
        )
        .unwrap();
        let style = tree.style(mount.named_node("probe").unwrap()).unwrap();
        assert_eq!(style.background, expected, "{expression}");
    }
}

#[test]
fn integer_indexing_and_nominal_fields_bind_before_prefix_operations() {
    let prelude = r#"struct Row { number: Int, flag: Bool }
const rows: List<Row> = [{number: 7, flag: false}]"#;
    assert_eq!(evaluate(prelude, "Int", "-rows[0].number"), (-7).into());
    assert_eq!(evaluate(prelude, "Bool", "!rows[0].flag"), true.into());
    assert!(output_blueprint(prelude, "Int", "rows[1.0].number").is_err());
    assert_eq!(evaluate(prelude, "Int", "rows[8].number"), UiValue::Null);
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
    assert_eq!(Y.merge(&latest, &"3".into()), None);
    assert_eq!(Y.project(&Vec2([1.0, f32::NAN])), None);
}

#[test]
fn ten_thousand_row_selection_dirties_only_the_previous_and_next_row() {
    let source = r#"@fret(1)
extern readonly selected: Int
extern readonly rows: List<Int>
export component Main() {
    col &body {
        for id in rows key id { row(bg: id == selected ? #ffffff : #000000) }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let selected = store.key::<i64>("selected");
    let rows = store.path("rows");
    assert!(store.set_typed(selected, 11));
    let values = (0_i64..10_000).map(UiValue::I64).collect::<Vec<_>>();
    assert!(store.set(rows, UiValue::from(values)));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    let body = mount.named_node("body").unwrap();
    assert_eq!(tree.children(body).len(), 10_000);
    let previous = tree.children(body)[11];
    let next = tree.children(body)[12];
    tree.clear_dirty();
    assert!(store.set_typed(selected, 12));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.dirty_nodes().len(), 2);
    assert!(tree.dirty_nodes().contains(&previous));
    assert!(tree.dirty_nodes().contains(&next));
    assert_eq!(tree.style(previous).unwrap().background, Color::BLACK);
    assert_eq!(tree.style(next).unwrap().background, Color::WHITE);
}
