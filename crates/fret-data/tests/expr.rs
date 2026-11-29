use std::{fmt::Write, sync::Arc};

use fret_core::{NodeKind, UiTree, layout::Direction};
use fret_data::{
    DataStore, PathId, UiValue,
    expr::{CompiledExpr, EvalScratch},
    i18n::{L10nRequest, Localizer},
    parse_blueprint,
    patch::mount_blueprint,
};

fn path(name: &str) -> PathId {
    match name {
        "a" | "player.count" | "name" => PathId(1),
        "b" | "$env.safe-top" => PathId(2),
        "$color-500" => PathId(3),
        "$space.2" => PathId(4),
        "$2d::size" => PathId(5),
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
                let arguments = args.by_ref().collect::<Vec<_>>();
                let [
                    ("number", UiValue::I64(count)),
                    ("title", UiValue::Str(title)),
                    ("message", UiValue::Str(message)),
                    ("name", UiValue::Str(name)),
                    ("missing", UiValue::Null),
                ] = arguments.as_slice()
                else {
                    panic!("unexpected localization arguments: {arguments:?}");
                };
                write!(out, "{name}: {count}, {title}, {message}").unwrap();
            }
            key => panic!("unexpected message key {key}"),
        }
        true
    }
}

#[test]
fn substitutes_compiled_arguments_in_formats_stack_ops_and_localizations() {
    let source = r#"
        template Card {
            text value="[{t('outer', number=n, title=title, message=message, name=info.profile.name, missing=info.missing)}]";
            text value="{title == 'item 3' ? message : info.profile.name}";
        }
        template Main {
            use Card n="{count + 2}" title="item {count}" message="{t('inner', count=count)}" info="{player}";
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
        template Item {
            box opacity="{selected == row_id ? bright : dim}";
        }
        template Main {
            for item=row in="{rows}" key=self {
                use Item row_id="{row}" bright="{on}" dim="{off + 0.125}";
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
