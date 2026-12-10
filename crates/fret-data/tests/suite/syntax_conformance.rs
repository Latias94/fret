use fret_core::UiTree;
use fret_data::{
    DataStore, UiValue,
    expr::{CompiledExpr, EvalScratch, PathAccessError},
    parse_blueprint,
};

#[test]
fn multiline_match_node_lowers_and_selects_each_alternative() {
    let source = include_str!("../../../fret-syntax/tests/fixtures/multiline_match_node.fret");
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let status = store.path("status");
    assert!(store.set(status, "Finished".into()));
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();

    for (value, key, absent, label) in [
        ("Pending", "active", "idle", "Active"),
        ("Running", "active", "idle", "Active"),
        ("Finished", "idle", "active", "Idle"),
    ] {
        assert!(store.set(status, value.into()));
        mount.flush(&mut tree, &mut store).unwrap();
        let node = tree.find_by_key(mount.root(), key).unwrap();
        assert_eq!(mount.active_prop(&store, node, "value"), Some(label.into()));
        assert!(tree.find_by_key(mount.root(), absent).is_none());
    }
}

#[test]
fn signed_minimum_lowers_exactly_in_expressions_and_cases() {
    let compile = |source| {
        CompiledExpr::compile_expr_with_match_domains(
            source,
            |_| Err(PathAccessError::InvalidPath),
            |_| None,
            Default::default(),
            |_| None,
        )
    };
    for (source, expected) in [
        ("-9223372036854775808", UiValue::I64(i64::MIN)),
        ("(- 9223372036854775808)", UiValue::I64(i64::MIN)),
        (
            "match (-9223372036854775808) { -9223372036854775808 => true, _ => false }",
            UiValue::Bool(true),
        ),
        (
            "match (-9223372036854775807) { -9223372036854775808 => true, _ => false }",
            UiValue::Bool(false),
        ),
    ] {
        let expr = compile(source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(
            expr.try_evaluate(&[], None, &mut EvalScratch::default())
                .unwrap(),
            expected,
            "{source}"
        );
    }
    for source in [
        "-9223372036854775809",
        "-(9223372036854775808)",
        "match (0) { -9223372036854775809 => true, _ => false }",
    ] {
        let error = compile(source).unwrap_err();
        assert!(
            error.to_string().contains("out-of-range number"),
            "{source}: {error}"
        );
    }
}
