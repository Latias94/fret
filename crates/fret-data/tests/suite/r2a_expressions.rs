use super::support;

use fret_core::UiTree;
use fret_data::{DataStore, UiValue, parse_blueprint, patch::mount_blueprint};
use support::{evaluate, output_blueprint};

#[test]
fn signed_and_unsigned_magnitudes_are_exact() {
    for (source, ty, expected) in [
        ("9223372036854775807", "Int", UiValue::I64(i64::MAX)),
        ("-9223372036854775808", "Int", UiValue::I64(i64::MIN)),
        ("18446744073709551615u64", "u64", UiValue::U64(u64::MAX)),
        ("9007199254740993u64", "u64", UiValue::U64(9007199254740993)),
    ] {
        assert_eq!(evaluate("", ty, source), expected, "{source}");
    }
    for (source, ty) in [
        ("9223372036854775808", "Int"),
        ("-9223372036854775809", "Int"),
        ("18446744073709551616u64", "u64"),
        ("1.0u64", "u64"),
        ("-0u64", "u64"),
        ("1e309", "Number"),
    ] {
        assert!(output_blueprint("", ty, source).is_err(), "{source}");
    }
}

#[test]
fn nullable_coalesce_and_unchosen_value_arms_are_lazy() {
    let prelude = r#"
const missing: Int? = null
const present: Int? = 7
const invalid: List<Int> = []
"#;
    for (source, expected) in [
        ("missing ?? 9", UiValue::I64(9)),
        ("present ?? invalid[0]", UiValue::I64(7)),
        ("false ? invalid[0] : 3", UiValue::I64(3)),
        (
            "match true { true => 1, false => invalid[0] }",
            UiValue::I64(1),
        ),
    ] {
        assert_eq!(evaluate(prelude, "Int", source), expected, "{source}");
    }
    assert_eq!(evaluate(prelude, "Int", "3 ?? 9"), 3.into());
}

#[test]
fn nominal_match_binds_full_unsigned_payloads_and_checks_coverage() {
    let declarations = "enum Reading { Missing, Value(u64) }";
    let expr = "match reading { .Missing => 0u64, .Value(value) => value }";
    for (variant, value) in [
        (".Value(18446744073709551615u64)", u64::MAX),
        (".Missing", 0),
    ] {
        let prelude = format!("{declarations}\nconst reading: Reading = {variant}");
        assert_eq!(evaluate(&prelude, "u64", expr), UiValue::U64(value));
        let error =
            output_blueprint(&prelude, "u64", "match reading { .Missing => 0u64 }").unwrap_err();
        assert!(error.message.contains("E213"), "{error}");
    }
}

#[test]
fn entry_port_reads_update_with_host_ingress() {
    let source = r#"@fret(1)
extern readonly count: Int
export component Main() {
    computed total: Int = count * 2
    out result: Int = total
    row
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let count = store.key::<i64>("count");
    assert!(store.set_typed(count, 2));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    assert_eq!(mount.output("result"), Some(&4.into()));
    assert!(store.set_typed(count, 9));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(mount.output("result"), Some(&18.into()));
}
