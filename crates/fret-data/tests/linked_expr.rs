#![cfg(feature = "source")]

mod support;

use fret_core::UiTree;
use fret_data::{
    DataStore, UiValue,
    runtime::{BundleMountOptions, FretBundle},
};
use fret_loader::{EntryPortKind, OP_LOAD_EXTERN, blake3_64};
use support::{evaluate, output_blueprint};

#[test]
fn only_explicit_format_strings_interpolate_and_validate_precision() {
    for (expression, expected) in [
        (r#""{hp} $(literal) \u{1F600}""#, "{hp} $(literal) 😀"),
        (r##"r#"{hp} $(literal) \n"#"##, r"{hp} $(literal) \n"),
        (
            r#"f"{{HP}} {true ? 2.125 : hp:.2} \u{1F600}""#,
            "{HP} 2.12 😀",
        ),
        (r#"/* note */ f"{1}""#, "1"),
    ] {
        assert_eq!(
            evaluate("const hp: Number = 7.0", "String", expression).as_str(),
            Some(expected)
        );
    }
    for (declaration, expression) in [
        ("extern readonly flag: Bool", r#"f"{flag:.2}""#),
        ("extern readonly number: u64", r#"f"{number:.2}""#),
        ("extern readonly caption: String", r#"f"{caption:.3}""#),
    ] {
        let error = output_blueprint(declaration, "String", expression).unwrap_err();
        assert!(error.message.contains("E210"), "{error}");
    }
}

#[test]
fn integer_arithmetic_and_comparison_preserve_exact_boundaries() {
    for (ty, expression, expected) in [
        ("u64", "18446744073709551614u64 + 1", UiValue::U64(u64::MAX)),
        (
            "u64",
            "18446744073709551615u64 / 3u64",
            UiValue::U64(u64::MAX / 3),
        ),
        ("Int", "-9223372036854775808", UiValue::I64(i64::MIN)),
        ("Int", "50 % 3", UiValue::I64(2)),
        (
            "Bool",
            "18446744073709551615u64 > 18446744073709551614u64",
            true.into(),
        ),
        (
            "Bool",
            "9007199254740993u64 != 9007199254740992u64",
            true.into(),
        ),
        ("Bool", "9007199254740993 > 9007199254740992", true.into()),
        (
            "Bool",
            "-9223372036854775808 >= -9223372036854775808.0",
            true.into(),
        ),
    ] {
        assert_eq!(evaluate("", ty, expression), expected, "{expression}");
    }
}

#[test]
fn dynamic_postfix_access_uses_the_declared_host_slots() {
    let source = r#"@fret(1)
struct Item { count: Int }
extern readonly items: List<Item?>
extern readonly index: Int
export component Main() {
    out count: Int = items[index]?.count ?? -1
    row
}
"#;
    let bundle = FretBundle::compile_single_module(source).unwrap();
    let reads: std::collections::BTreeSet<_> = (0..)
        .map_while(|id| bundle.dag(id))
        .flat_map(|dag| dag.sources().collect::<Vec<_>>())
        .filter_map(|source| (source.opcode == OP_LOAD_EXTERN).then_some(source.a))
        .collect();
    assert_eq!(reads.len(), 2);

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let items = store.path("items");
    let index = store.path("index");
    assert!(store.set(
        items,
        UiValue::List([UiValue::List([7.into()].into()), UiValue::Null].into())
    ));
    assert!(store.set(index, 0.into()));
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[items, index],
                ..Default::default()
            },
        )
        .unwrap();
    let port = mount
        .entry_ports()
        .iter()
        .find(|port| {
            port.port_kind == EntryPortKind::Out && port.port_name_hash == blake3_64(b"count")
        })
        .unwrap()
        .port_id;
    assert_eq!(mount.output(port), Some(&7.into()));
    assert!(store.set(index, 1.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(mount.output(port), Some(&(-1).into()));
    assert!(store.set(index, 2.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(mount.output(port), Some(&UiValue::Null));
}

#[test]
fn match_checks_closed_and_nullable_domains_and_evaluates_one_arm() {
    assert_eq!(
        evaluate("", "Int", "match true { true => 9, false => 1 % 0 }"),
        9.into()
    );
    for (prelude, expression) in [
        (
            "extern readonly flag: Bool?",
            "match flag { true => 1, false => 2 }",
        ),
        (
            "extern readonly label: String",
            r#"match label { "ok" => 1 }"#,
        ),
        ("", "match 1 { 1 => 2 }"),
        ("", r#"match true { true => 1, false => "wrong type" }"#),
    ] {
        let error = output_blueprint(prelude, "Int", expression).unwrap_err();
        assert!(error.message.starts_with('E'), "{expression}: {error}");
    }
    let blueprint = output_blueprint(
        "extern readonly flag: Bool?",
        "Int",
        "match flag { true => 1, false => 2, null => 3 }",
    )
    .unwrap();
    let mut store = DataStore::new();
    let flag = store.path("flag");
    let mut tree = UiTree::new();
    let mut mount =
        fret_data::patch::mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
    for (value, expected) in [(UiValue::Null, 3), (true.into(), 1), (false.into(), 2)] {
        let _ = store.set(flag, value);
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(mount.output("result"), Some(&UiValue::I64(expected)));
    }
}
