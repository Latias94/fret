use std::sync::Arc;

use fret_data::{
    BlueprintError, PathId, UiValue, ValueKind,
    expr::{CompiledExpr, EvalScratch, PathAccess, PathAccessError},
    parse_blueprint,
    patch::CompiledModule,
    value::UiObject,
};

fn compile(declarations: &str) -> Result<Arc<CompiledModule>, BlueprintError> {
    parse_blueprint(&format!(
        r#"@fret(1)
export struct Item {{ label: String; }}
export struct Other {{ label: String; }}
extern readonly numbers: List<Int>
extern readonly labels: Map<String>
extern readonly items: List<Item>
extern readonly nested: List<Map<List<Int>>>
extern readonly optional: Map<Int?>?
extern readonly position: Vec3
extern readonly index: u64
extern readonly key: String
extern readonly row_key: RowKey
{declarations}
template Main {{}}
"#,
    ))?
    .compile(&[])
}

#[test]
fn linked_indexes_preserve_element_types_and_make_absence_part_of_the_result_type() {
    compile(
        r#"
computed number: Int? = numbers[index]
computed label: String? = labels[key]
computed projected: String? = items[0].label
computed maybe: Int? = optional[key]
computed row_label: String? = labels[row_key]
computed cell: Int? = nested[0][key][0u64]
computed channel: Number? = position[index]
computed missing_channel: Number? = position[3]
computed literal: Int? = [1, 2][index]
computed empty_list: Int? = [][0]
computed empty_map: String? = {}["missing"]
computed fallback: Int = numbers[index] ?? 7
computed offset: Number = (position[index] ?? 0.0) + 1
"#,
    )
    .unwrap();

    for declaration in [
        "computed result: Int = numbers[index]",
        "computed result: u64? = numbers[index]",
        "computed result: String = labels[key]",
        "computed result: Other? = items[0]",
        "computed result: String = items[0].label",
        "computed result: Number = position[index]",
        "computed result: Number = position[0]",
        "computed result: Int = [1, 2][index]",
        "template Probe { let selected = items[0]; let present: Item = selected; }",
    ] {
        let error = compile(declaration).unwrap_err();
        assert!(
            error.message.contains("expression type"),
            "{declaration}: {error}",
        );
    }
}

#[test]
fn known_index_key_kinds_are_checked_including_nested_operands() {
    for (declaration, diagnostic) in [
        (
            "computed result: String? = labels[0u64]",
            "map index requires a String key",
        ),
        (
            "computed result: Int = numbers[key] ?? 0",
            "list and vector indices require Int or u64",
        ),
        (
            "computed result: Number? = position[1.0]",
            "list and vector indices require Int or u64",
        ),
        (
            "computed result: Int? = numbers[4 / 2]",
            "list and vector indices require Int or u64",
        ),
        (
            "computed result: Number = position[index] + 1",
            "invalid arithmetic operand types",
        ),
        (
            "computed result: Number = position[0] + 1",
            "invalid arithmetic operand types",
        ),
        (
            "computed result: Int = numbers[0] + 1",
            "invalid arithmetic operand types",
        ),
        (
            "computed result: Int = -optional[key]",
            "invalid arithmetic operand types",
        ),
    ] {
        let error = compile(declaration).unwrap_err();
        assert!(error.message.contains(diagnostic), "{declaration}: {error}");
    }
}

#[test]
fn list_map_and_vector_lookup_misses_are_null_without_a_fault() {
    use UiValue::{F64, I64, Null, U64, Vec2, Vec3, Vec4};

    let fields = UiObject::from([
        ("$u64".into(), "business".into()),
        ("1".into(), "text".into()),
    ]);
    let values = [
        Null,
        UiValue::List([I64(7), I64(9)].into()),
        UiValue::Object(fields.into()),
        Vec2([1.0, 2.0]),
        Vec3([1.0, 2.0, 3.0]),
        Vec4([1.0, 2.0, 3.0, 4.0]),
        U64(1),
    ];
    let kind = |path: &str| match path {
        "v2" => Some(ValueKind::Vec2),
        "v3" => Some(ValueKind::Vec3),
        "v4" => Some(ValueKind::Vec4),
        _ => None,
    };
    let resolve = |path: &str| {
        PathAccess::resolve(path, kind).map(|access| {
            access.map_base(|base| match base {
                "list" => PathId(1),
                "map" => PathId(2),
                "v2" => PathId(3),
                "v3" => PathId(4),
                "v4" => PathId(5),
                "key" => PathId(6),
                _ => panic!("unexpected path {base}"),
            })
        })
    };

    let mut scratch = EvalScratch::default();
    for (source, expected) in [
        ("list[0]", I64(7)),
        ("list[1u64]", I64(9)),
        ("list[-1]", Null),
        ("list[2]", Null),
        ("list[18446744073709551615u64]", Null),
        ("list[1.0]", Null),
        (r#"map["$u64"]"#, "business".into()),
        (r#"map["missing"]"#, Null),
        ("map[key]", Null),
        ("v2[1]", F64(2.0)),
        ("v2[2]", Null),
        ("v3[2u64]", F64(3.0)),
        ("v3[3u64]", Null),
        ("v4[3]", F64(4.0)),
        ("v4[4]", Null),
        ("v4[-1]", Null),
        ("v4[key]", F64(2.0)),
        ("v4[18446744073709551615u64]", Null),
        ("null[0]", Null),
    ] {
        let expr = CompiledExpr::compile_expr_with_access(source, resolve).unwrap();
        assert_eq!(
            expr.try_evaluate(&values, None, &mut scratch),
            Ok(expected),
            "{source}",
        );
    }

    assert_eq!(
        PathAccess::resolve("v2[2]", kind),
        Err(PathAccessError::ChannelOutOfRange),
    );
}
