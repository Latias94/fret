mod support;

use fret_syntax::ast::{self, AstNode, BindingMode, Expr, ParamMode};
use fret_syntax::{DiagnosticCode as D, SyntaxKind as K, *};
use support::assert_lossless;

fn ok(parser: fn(&str) -> Parse, source: &str) -> Parse {
    let parsed = parser(source);
    assert_lossless(&parsed, source);
    assert!(parsed.is_ok(), "{source:?}: {:#?}", parsed.diagnostics());
    parsed
}

fn invalid(parser: fn(&str) -> Parse, source: &str) -> Parse {
    let parsed = parser(source);
    assert_lossless(&parsed, source);
    assert!(!parsed.is_ok(), "unexpectedly valid: {source:?}");
    parsed
}

fn expression(source: &str) -> Expr {
    ok(parse_expr, source)
        .root()
        .children()
        .find_map(Expr::cast)
        .unwrap()
}

fn expect_code(parsed: &Parse, code: D) -> &Diagnostic {
    parsed
        .diagnostics()
        .iter()
        .find(|d| d.code == code)
        .unwrap_or_else(|| panic!("expected {code:?}: {:?}", parsed.diagnostics()))
}

#[test]
fn lexical_identifiers_use_the_closed_reserved_set() {
    let structural = [
        "let",
        "if",
        "else",
        "match",
        "for",
        "in",
        "when",
        "as",
        "part",
        "export",
        "override",
        "slot",
        "fill",
        "on",
        "set",
        "emit",
        "provide",
        "consume",
        "command_context",
    ];
    assert_eq!(structural.len(), 19);
    for word in structural {
        assert!(is_value_name(word));
        let source = format!("pkg::{word}");
        expect_code(&invalid(parse_expr, &source), D::InvalidIdentifier);
        assert!(matches!(expression(&format!(".{word}")), Expr::DotEnum(_)));
        assert!(matches!(
            expression(&format!("item.{word}")),
            Expr::Field(_)
        ));
        ok(parse_expr, &format!("{{ {word}: 1 }}"));
    }
    for word in ["true", "false", "null"] {
        assert!(!is_value_name(word));
        assert!(matches!(expression(word), Expr::Literal(_)));
        invalid(parse_expr, &format!(".{word}"));
        invalid(parse_expr, &format!("item.{word}"));
        invalid(parse_token_path, &format!("theme.{word}"));
    }
    for word in [
        "state",
        "event",
        "out",
        "action",
        "extern",
        "computed",
        "tokens",
        "theme",
        "extends",
        "from",
        "to",
        "at",
        "key",
        "wraps",
        "using",
        "write_intent",
        "auto",
        "_idx",
        "_0",
        "a1_0",
    ] {
        assert!(matches!(expression(word), Expr::Name(_)), "{word}");
    }
    for name in ["__a", "a__b", "_", "a_", "kebab-case", "Upper"] {
        assert!(!is_value_name(name), "{name}");
    }
    for name in ["PascalCase", "URL2", "UI", "T"] {
        ok(parse_type, name);
    }
    invalid(parse_type, "Pascal_Case");
    invalid(parse_top_item, "struct S { _private: Int }");
    invalid(parse_top_item, "export const _private: Int = 1");
    invalid(parse_top_item, "component C(_private: Int) {}");
    ok(parse_top_item, "const _private: Int = 1");
}

#[test]
fn kebab_spelling_remains_subtraction() {
    let Expr::Binary(binary) = expression("kebab-case") else {
        panic!("expected subtraction")
    };
    assert_eq!(binary.operator().unwrap().kind(), K::Minus);
    assert_eq!(
        binary
            .operands()
            .map(|expr| expr.syntax().text().to_owned())
            .collect::<Vec<_>>(),
        ["kebab", "case"]
    );
    invalid(parse_expr, "{ kebab-case: 1 }");
    invalid(parse_body_item, "text(kebab-case: 1)");
    invalid(parse_token_path, "surface.light-blue");
    invalid(parse_selector, ".light-blue");
}

#[test]
fn scalar_color_and_numeric_limits() {
    for suffix in [
        "px", "dp", "rem", "vw", "vh", "vmin", "vmax", "fr", "x", "%", "ms", "s", "deg", "rad",
        "turn", "u64",
    ] {
        assert!(matches!(
            expression(&format!("10_000{suffix}")),
            Expr::Literal(_)
        ));
    }
    for number in [
        "0",
        "0.0",
        "1_000.0_00",
        "0.5turn",
        "18_446_744_073_709_551_615u64",
        "-1_000",
        "0 % 2",
    ] {
        ok(parse_expr, number);
    }
    for source in [
        "1.5u64", "23sp", "23pt", "23em", "100sec", "1e5", "1__5dp", "4dp2", "25_px",
    ] {
        let p = invalid(parse_expr, source);
        let d = expect_code(&p, D::InvalidNumberSuffix);
        assert_eq!(d.spec_code(), Some("E104"));
        assert_eq!(d.range, TextRange::new(0, source.len() as u32));
    }
    for source in ["0.", ".5", "-1u64", "50%2"] {
        invalid(parse_expr, source);
    }
    for color in ["#abC", "#abcd", "#123456", "#abcdef00"] {
        assert!(matches!(expression(color), Expr::Literal(_)));
    }
    for source in ["#", "#ab", "#12345", "#ff00gg", "#abc_", "#123456789"] {
        let p = invalid(parse_expr, source);
        let d = expect_code(&p, D::InvalidColor);
        assert_eq!(d.spec_code(), Some("E103"));
        assert_eq!(d.range, TextRange::new(0, source.len() as u32));
    }
}

#[test]
fn reserved_punctuation_and_optional_chaining() {
    let source = "?. <=> <=>? := => -> .. ... ?? || && == != <= >= >> >>=";
    let lexed = lexer::lex(source, ParseLimits::default());
    assert!(lexed.diagnostics.is_empty());
    assert_eq!(
        lexed
            .tokens
            .iter()
            .filter_map(|token| (!token.kind.is_trivia()).then_some(token.kind))
            .collect::<Vec<_>>(),
        [
            K::QuestionDot,
            K::Bind,
            K::BindForward,
            K::ColonEq,
            K::Arrow,
            K::ThinArrow,
            K::DotDot,
            K::Ellipsis,
            K::Coalesce,
            K::Or,
            K::And,
            K::EqEq,
            K::NotEq,
            K::Le,
            K::Ge,
            K::GtGt,
            K::GtGtEq,
            K::Eof
        ]
    );
    let Expr::Field(field) = expression("data?.[i].Label") else {
        panic!("expected a field")
    };
    assert_eq!(field.member().unwrap().text(), "Label");
    let Expr::Index(index) = field.receiver().unwrap() else {
        panic!("expected an index")
    };
    assert!(index.is_optional());
    assert_eq!(index.index().unwrap().syntax().text(), "i");
    let Expr::Field(field) = expression("flag?.fit") else {
        panic!("expected an optional field")
    };
    assert!(field.is_optional());
    assert!(matches!(expression("flag ? .fit : 1fr"), Expr::Ternary(_)));
    invalid(parse_expr, "flag?.fit:1fr");
}

#[test]
fn token_paths_handles_and_dot_enums() {
    for source in [
        "st.type.body_md",
        "pkg::StudioTokens.space[\"2xs\"]",
        "pkg::sub::Tokens.fill",
        "env.hdr_headroom",
        "Package[\"slash/key\"]",
        r##"Package[r#"slash/key"#]"##,
    ] {
        ok(parse_token_path, source);
        assert!(matches!(expression(&format!("${source}")), Expr::Token(_)));
    }
    let Expr::Token(query) = expression("$pkg::Tokens.fill[\"a\"].x") else {
        panic!("expected token path")
    };
    let path = query.path().unwrap();
    assert_eq!(path.head().count(), 2);
    assert!(matches!(
        path.segments().nth(1),
        Some(ast::TokenSegment::StringIndex(_))
    ));
    for source in [
        "$(app::Tokens.x)",
        "$ view.width",
        "$Pkg::Tokens.a",
        "$tokens.\nsize",
        "& name",
        "&part",
        "&_",
    ] {
        invalid(parse_expr, source);
    }
    let Expr::Handle(handle) = expression("&cafe") else {
        panic!("expected handle")
    };
    assert_eq!(handle.name().unwrap().text(), "cafe");
    let Expr::DotEnum(dot) = expression(".Message(text: \"hi\")") else {
        panic!("expected dot enum")
    };
    assert_eq!(dot.member().unwrap().text(), "Message");
    assert_eq!(
        dot.arguments()
            .next()
            .unwrap()
            .key()
            .unwrap()
            .syntax()
            .text(),
        "text"
    );
}

#[test]
fn token_queries_can_be_indexed_by_postfix_expressions() {
    let Expr::Index(index) = expression("$schema.items[0]") else {
        panic!("expected postfix index")
    };
    let Expr::Token(query) = index.receiver().unwrap() else {
        panic!("expected token query")
    };
    assert_eq!(query.path().unwrap().syntax().text(), "schema.items");
    let Expr::Literal(value) = index.index().unwrap() else {
        panic!("expected numeric index")
    };
    assert_eq!(value.value().unwrap().text(), "0");
}

#[test]
fn angle_lists_split_raw_closers_and_preserve_types() {
    let cases = [
        "List<Map<String, Option<Int>>>",
        "Box<List<Int>>",
        "Secret<(String, Number?)>?",
        "(Int?, Number)",
        "(T?)?",
        "pkg::Module<\nBox<(Int, Number)>,\n>",
    ];
    for source in cases {
        ok(parse_type, source);
    }
    for source in [
        "(Int)",
        "(Int,)",
        "List<>",
        "Int??",
        "Box<List<Int> =",
        "Box<List<Int>>> ",
    ] {
        invalid(parse_type, source);
    }
    for (source, tail) in [
        ("const a: List<Int>=[]", &[">", "="][..]),
        ("const b: Box<List<Int>>=[]", &[">", ">", "="][..]),
        (
            "const c: Box<List<List<Int>>>=[]",
            &[">", ">", ">", "="][..],
        ),
    ] {
        let parsed = ok(parse_top_item, source);
        let actual = assert_lossless(&parsed, source)
            .into_iter()
            .filter(|t| matches!(t.kind(), K::Gt | K::Ge | K::GtGt | K::GtGtEq | K::Eq))
            .map(|t| t.text().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(actual, tail);
    }
    let Expr::Call(call) = expression("pkg::id::<List<Int?>,>::<T>(value)") else {
        panic!("expected call")
    };
    assert_eq!(call.name().unwrap().turbofishes().count(), 2);
}

#[test]
fn raw_slice_tuple_indices_apply_to_reads_and_places() {
    let Expr::Field(last) = expression("deep?.0.10.200") else {
        panic!("expected projection")
    };
    assert_eq!(last.member().unwrap().text(), "200");
    let Expr::Field(middle) = last.receiver().unwrap() else {
        panic!("expected projection")
    };
    assert_eq!(middle.member().unwrap().text(), "10");
    let Expr::Field(first) = middle.receiver().unwrap() else {
        panic!("expected projection")
    };
    assert!(first.is_optional());
    assert_eq!(first.member().unwrap().text(), "0");
    let parsed = ok(parse_body_item, "Input(value <=> deep.0.10[choice + 1])");
    let place = parsed
        .root()
        .descendants()
        .find_map(ast::Writable::cast)
        .unwrap();
    let project = place
        .projections()
        .map(|p| p.syntax().text().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(project, [".0", ".10", "[choice + 1]"]);
    for source in ["deep.00", "deep.0.01", "deep.1_0", "deep.0.10dp"] {
        expect_code(&invalid(parse_expr, source), D::InvalidIdentifier);
    }
    invalid(parse_body_item, "Input(value <=> deep?.0)");
}

#[test]
fn format_delimiters_and_precision_are_contextual() {
    let source = r###"f"{{row}} {call({ field: [r#"}"#, "("] }, f"{name ?? "Guest"}"):.18} {a ? b ? 0.0 : 1.0 : 2.0:.0}""###;
    let Expr::Format(fmt) = expression(source) else {
        panic!("expected format")
    };
    let slots = fmt.interpolations().collect::<Vec<_>>();
    assert_eq!(slots[0].precision(), Some(18));
    assert!(matches!(slots[0].expression().unwrap(), Expr::Call(_)));
    assert_eq!(slots[1].precision(), Some(0));
    assert!(matches!(slots[1].expression().unwrap(), Expr::Ternary(_)));
    for n in 0..=18 {
        let src = format!("{{f::<List<Int?>>(a?.[0]):.{n}}}");
        let parsed = ok(parse_interpolation, &src);
        let interpolation = parsed
            .root()
            .children()
            .find_map(ast::Interpolation::cast)
            .unwrap();
        assert_eq!(interpolation.precision(), Some(n));
    }
    for source in [r#"f"{x:.19}""#, r#"f"{hp:.100}""#, "hp:.", "hp:-2"] {
        let parser = if source.starts_with("f\"") {
            parse_expr
        } else {
            parse_interpolation
        };
        expect_code(&invalid(parser, source), D::InvalidPrecision);
    }
    invalid(parse_expr, r#"f"{a ? b:.2}""#);
    invalid(parse_expr, r#"f"lonely }""#);
    ok(parse_interpolation, "x:.2 /* comments { } */");
}

#[test]
fn format_precision_requires_adjacent_colon_and_dot() {
    for gap in [" ", "\t", " /* gap */ ", "\r\n", "// gap\n"] {
        for (parser, prefix, suffix) in [
            (
                parse_expr as fn(&str) -> Parse,
                "f\"{x:",
                ".2} tail {y:.1}\"",
            ),
            (parse_interpolation, "x:", ".2"),
        ] {
            let source = format!("{prefix}{gap}{suffix}");
            let parsed = invalid(parser, &source);
            let [diagnostic] = parsed.diagnostics() else {
                panic!("{source:?}: {:?}", parsed.diagnostics());
            };
            assert_eq!(diagnostic.code, D::InvalidPrecision);
            assert_eq!(
                diagnostic.range,
                TextRange::new(prefix.len() as u32, (prefix.len() + gap.len()) as u32)
            );
        }
    }
}

#[test]
fn format_parts_preserve_source_order_and_segment_types() {
    use ast::FmtPart::{Escape, Interpolation, Text};

    let Expr::Format(fmt) = expression(r#"f"Score {{\n{x:.2}}} / {f"{name}"}!""#) else {
        panic!("expected format string")
    };
    let parts = fmt.parts().collect::<Vec<_>>();
    let [
        Text(label),
        Escape(open),
        Escape(line_break),
        Interpolation(score),
        Escape(close),
        Text(separator),
        Interpolation(nested),
        Text(tail),
    ] = parts.as_slice()
    else {
        panic!("unexpected format parts: {parts:?}")
    };
    assert_eq!(label.text(), "Score ");
    assert_eq!(open.text(), "{{");
    assert_eq!(line_break.text(), r"\n");
    assert_eq!(score.expression().unwrap().syntax().text(), "x");
    assert_eq!(score.precision(), Some(2));
    assert_eq!(close.text(), "}}");
    assert_eq!(separator.text(), " / ");
    assert!(matches!(nested.expression().unwrap(), Expr::Format(_)));
    assert_eq!(tail.text(), "!");
}

#[test]
fn trailing_operators_and_delimiter_modes() {
    for source in [
        "a +\nb *\n-\nc",
        "x.\nLabel?.\nchild",
        "x?.\n[0]",
        "flag ? \n.fit :\n1fr",
        "(a\n+ b)",
        "[\n(xs\n[0]),\n]",
        "{ x: 1\n+ 2, y: match z {\n_ => 0,\n} }",
        "f\"{x\n[0]}\"",
        "a + /* outer /* inner */\n*/ b",
    ] {
        ok(parse_expr, source);
    }
    for source in [
        "a\n+ b",
        "a\n.name",
        "a\n?.name",
        "a\n[0]",
        "f\n(x)",
        "a /*\n*/ + b",
    ] {
        invalid(parse_expr, source);
    }
    ok(
        parse_top_item,
        "component A<T>(x: List<\nT\n>)\nwraps headless::A\n{ node; node }",
    );
    ok(
        parse_top_item,
        "skin A { x: 1 /* outer /* inner */\r\n*/ y: 2 }",
    );
    invalid(parse_top_item, "skin A { x: 1 /* single */ y: 2 }");
    ok(parse_top_item, "enum A\n{ One,\nTwo,\n}");
    invalid(parse_top_item, "enum A { One\nTwo }");
    ok(parse_top_item, "fn f() -> Int {\nlet x =\n1;\nx +\n2\n}");
    invalid(parse_top_item, "fn f() -> Int {\nlet x = 1;\nx\n+ 2\n}");
}

#[test]
fn pratt_precedence_and_non_associative_comparisons() {
    let Expr::Ternary(ternary) = expression("a ?? b || c && d == e < f + g * -h.p ? i : j ? k : l")
    else {
        panic!("expected ternary")
    };
    let parts = ternary.operands().collect::<Vec<_>>();
    assert!(matches!(&parts[2], Expr::Ternary(_)));
    let Expr::Binary(coalesce) = &parts[0] else {
        panic!("expected coalesce")
    };
    assert_eq!(coalesce.operator().unwrap().kind(), K::Coalesce);
    let mut rhs = coalesce.operands().nth(1).unwrap();
    for operator in [K::Or, K::And, K::EqEq, K::Lt, K::Plus, K::Star] {
        let Expr::Binary(binary) = rhs else {
            panic!("expected binary for {operator:?}")
        };
        assert_eq!(binary.operator().unwrap().kind(), operator);
        rhs = binary.operands().nth(1).unwrap();
    }
    let Expr::Prefix(prefix) = rhs else {
        panic!("expected prefix")
    };
    assert!(matches!(prefix.operand().unwrap(), Expr::Field(_)));
    let Expr::Binary(sub) = expression("x - y - z") else {
        panic!("expected subtraction")
    };
    assert!(matches!(sub.operands().next().unwrap(), Expr::Binary(_)));
    let Expr::Binary(coalesce) = expression("a ?? b ?? c") else {
        panic!("expected coalesce")
    };
    assert!(matches!(
        coalesce.operands().nth(1).unwrap(),
        Expr::Binary(_)
    ));
    for source in ["a < b > c", "a == b != c", "a <= b >= c"] {
        expect_code(&invalid(parse_expr, source), D::ChainedComparison);
    }
    for source in ["(a < b) < c", "a == (b == c)", "x < y == z > q"] {
        ok(parse_expr, source);
    }
}

#[test]
fn declarations_and_value_bodies_have_typed_children() {
    let source = r##"@fret(1)
export import "./types.fret" as types
export(package) { Result as Answer, elapsed as delay } from "./time.fret"
import { T as U, input as source } from r#"./values.fret"#
export enum Vote<T>
@deprecated(note: "use Choice")
{ One(T), Pair(first: T, second: Int) @deprecated(note: "old pair"), Empty }
export struct Choice<T> {
    label: String = "yes"
    choice: T,
}
type Entry<T> = (Secret<T?>, List<T>)?
const pick: Int = match flag { true => 1, false => 2 }
context ui::unexpected: Int
"##;
    let bad = invalid(parse, source);
    expect_code(&bad, D::MissingColon);
    let source = source.replace(
        "context ui::unexpected: Int\n",
        r#"context caption: String = "empty"
export fn first<T>(item: T, _: String) -> T
@deprecated(note: "Use something else") {
    let copy = item
    copy
}
export(package) extern readonly secret label: String = "host.label"
action save(String) = "host.save"
state count: Int = 1
computed length: Int @deprecated(note: "use count") = count
let (left, (_, last)): (Int, (Int, Int)) = (1, (2, 3))
"#,
    );
    let parsed = ok(parse, &source);
    let module = ast::Module::cast(parsed.root()).unwrap();
    let root = module.syntax();
    let enum_ = ast::child::<ast::Enum>(root).unwrap();
    assert_eq!(
        enum_.type_params().unwrap().names().next().unwrap().text(),
        "T"
    );
    assert_eq!(enum_.deprecations().count(), 1);
    let cases = enum_.cases().collect::<Vec<_>>();
    assert!(cases[0].payload().unwrap().positional().is_some());
    assert_eq!(cases[1].payload().unwrap().fields().count(), 2);
    assert_eq!(cases[1].deprecations().count(), 1);
    let alias = ast::child::<ast::TypeAlias>(root).unwrap();
    let tuple = alias.type_expr().unwrap();
    assert!(tuple.is_nullable());
    assert_eq!(tuple.tuple().unwrap().elements().count(), 2);
    let function = ast::child::<ast::FnDecl>(root).unwrap();
    let block = function.pure_block().unwrap();
    assert_eq!(block.tail().unwrap().syntax().text(), "copy");
    assert_eq!(block.bindings().count(), 1);
    let extern_ = ast::child::<ast::Extern>(root).unwrap();
    assert!(
        extern_.is_readonly() && extern_.is_secret() && extern_.visibility().unwrap().is_package()
    );
    assert_eq!(extern_.host_name().unwrap().text(), "\"host.label\"");
    assert_eq!(
        ast::child::<ast::PureAlias>(root)
            .unwrap()
            .pattern()
            .unwrap()
            .elements()
            .count(),
        2
    );
    for source in ["export action save()", "export extern output: Int"] {
        let p = invalid(parse_top_item, source);
        assert_eq!(
            expect_code(&p, D::PublicExportHostBinding).spec_code(),
            Some("E109")
        );
    }
    invalid(parse_top_item, "action write_intent()");
    invalid(parse_top_item, "component Test() { event write_intent() }");
}

#[test]
fn tokens_themes_skins_keyframes_and_mod_items() {
    let source = r##"@fret(1)
export tokens Colors as c
{
    fill
    {
        "2xs": Length = 2dp @deprecated(note: "use xs")
        pale: Color = #fff
    }
    alpha: Ratio = 50%
}
export theme pale for pkg::Colors extends pkg::base { fill { "2xs" = 3dp; pale = #aaa } }
skin Base { bg: #fff }
export skin Row(selected: State? = .Ready) {
    ...Base
    ...pkg::Axis(major: .inline)
    part fill {
        when selected != null { let thick = 2dp; width: thick }
    }
    @transition(prop: .bg, duration: 8ms)
}
keyframes motion
{
    from { opacity: 0 }
    50% { opacity: 0.75; emit midway() }
    to { opacity: 1 }
}
@mod override pkg::Card {
    part thumb {
        when .hover { bg: #fa0 }
        @animation(frames: motion, duration: 50ms, track: "light")
    }
}
"##;
    let parsed = ok(parse, source);
    let root = parsed.root();
    let module = ast::Module::cast(root.clone()).unwrap();
    assert_eq!(
        module
            .themes()
            .next()
            .unwrap()
            .base()
            .unwrap()
            .syntax()
            .text(),
        "pkg::base"
    );
    let row = module.skins().last().unwrap();
    assert!(
        row.parameters()
            .next()
            .unwrap()
            .type_expr()
            .unwrap()
            .is_nullable()
    );
    assert_eq!(
        row.body()
            .unwrap()
            .items()
            .filter(|item| item.syntax().kind() == K::SkinSpread)
            .count(),
        2
    );
    let motion = ast::child::<ast::Keyframes>(&root).unwrap();
    let middle = motion.frames().nth(1).unwrap();
    assert_eq!(middle.position().unwrap().text(), "50%");
    assert_eq!(
        middle
            .emissions()
            .next()
            .unwrap()
            .action()
            .unwrap()
            .syntax()
            .text(),
        "midway"
    );
    assert_eq!(
        module
            .mod_overrides()
            .next()
            .unwrap()
            .body()
            .unwrap()
            .parts()
            .count(),
        1
    );
    for source in [
        "theme bare {}",
        "skin A(x: List<Int>) {}",
        "skin A { part a { part b {} } }",
        "@mod override A { color: #fff }",
        "@mod override A { part a { ...Base } }",
        "keyframes pulse { 25px { opacity: 1 } }",
        "keyframes pulse { 101% {} }",
        "keyframes pulse { 100.000_000_000_000_000_001% {} }",
    ] {
        invalid(parse_top_item, source);
    }
}

#[test]
fn ll2_prop_list_and_arg_dispatch() {
    let parsed = ok(
        parse_body_item,
        "text(content, when: true, fill <=> current, state <=>? a ?? b using .blur | .enter)",
    );
    let node = parsed.root().children().find_map(ast::Node::cast).unwrap();
    let actuals = node.actuals().unwrap();
    let args = actuals.arguments().collect::<Vec<_>>();
    assert!(matches!(args[0].expression().unwrap(), Expr::Name(_)));
    for (arg, key, mode) in [
        (&args[1], "when", BindingMode::Read),
        (&args[2], "fill", BindingMode::Write),
        (&args[3], "state", BindingMode::Forward),
    ] {
        assert_eq!(arg.key().unwrap().syntax().text(), key);
        assert_eq!(arg.binding().unwrap().mode(), Some(mode));
    }
    let Expr::Call(call) = expression("pick(state, fill: .overlay, value: x ? y : z)") else {
        panic!("expected call")
    };
    let args = call.arguments().collect::<Vec<_>>();
    assert!(args[0].key().is_none());
    assert_eq!(args[1].key().unwrap().syntax().text(), "fill");
    assert!(matches!(args[2].value().unwrap(), Expr::Ternary(_)));
    invalid(parse_expr, "pick(value <=> x)");
    for source in ["Button(disabled)", "text(1, 2)", "text(size: 2dp, \"hi\")"] {
        let parsed = invalid(parse_body_item, source);
        assert_eq!(
            expect_code(&parsed, D::InvalidPositionalProperty).spec_code(),
            Some("E408")
        );
    }
}

#[test]
fn ll2_case_and_pat_arg_dispatch() {
    let Expr::Match(match_) = expression(
        "match value { .Pair(left: lhs, right: rhs, ...) => lhs, pkg::Result::Empty => 0, key => key }",
    ) else {
        panic!("expected match")
    };
    let arms = match_.arms().collect::<Vec<_>>();
    let first = arms[0]
        .pattern()
        .unwrap()
        .cases()
        .next()
        .unwrap()
        .dot_case()
        .unwrap();
    let args = first.arguments().collect::<Vec<_>>();
    assert_eq!(args[0].key().unwrap().syntax().text(), "left");
    assert_eq!(
        args[0]
            .pattern()
            .unwrap()
            .cases()
            .next()
            .unwrap()
            .binder()
            .unwrap()
            .identifier()
            .unwrap()
            .text(),
        "lhs"
    );
    assert!(args[2].is_rest());
    let second = arms[1]
        .pattern()
        .unwrap()
        .cases()
        .next()
        .unwrap()
        .variant()
        .unwrap();
    assert_eq!(second.syntax().text(), "pkg::Result::Empty");
    assert!(
        arms[2]
            .pattern()
            .unwrap()
            .cases()
            .next()
            .unwrap()
            .binder()
            .is_some()
    );
    for source in [
        "match v { .Pair(x, right: y) => x }",
        "match v { .Pair(..., x) => x }",
        "match v { .Pair(..., ...) => x }",
        "match v { pkg::lower => 0 }",
        "match v { (x,) => x }",
        "match v { .One(x) | .Two(y) => 0 }",
    ] {
        invalid(parse_expr, source);
    }
    ok(
        parse_expr,
        "match (value, ix) { (.Left(x), 0) | (.Right(x), 1) => x, (_, _) => -1 }",
    );
}

#[test]
fn ll2_bind_field_payload_and_context_item_dispatch() {
    let source = r#"component Counter() {
    event carry(Num)
    event count(n: Int, fill: String)
    frame {
        command_context { mask: enabled; mask close }
        on update(n: count, fill: _, ...) => set tally = count
        on clear(count, _, ...) => emit reset(count)
    }
}"#;
    let p = ok(parse_top_item, source);
    let component = p.root().children().find_map(ast::Component::cast).unwrap();
    let events = component.body().unwrap();
    let events = ast::children::<ast::Event>(events.syntax()).collect::<Vec<_>>();
    assert!(events[0].payload().unwrap().positional().is_some());
    assert_eq!(events[1].payload().unwrap().fields().count(), 2);
    let context = component
        .syntax()
        .descendants()
        .find_map(ast::CommandContext::cast)
        .unwrap();
    assert_eq!(
        context
            .entries()
            .next()
            .unwrap()
            .key()
            .unwrap()
            .syntax()
            .text(),
        "mask"
    );
    assert_eq!(
        context
            .masks()
            .next()
            .unwrap()
            .key()
            .unwrap()
            .syntax()
            .text(),
        "close"
    );
    let handlers = component
        .syntax()
        .descendants()
        .filter_map(ast::On::cast)
        .collect::<Vec<_>>();
    assert!(handlers[0].binding_fields().next().unwrap().key().is_some());
    assert!(handlers[1].binding_fields().next().unwrap().key().is_none());
    assert!(handlers[1].binding_fields().last().unwrap().is_rest());
    invalid(parse_top_item, "action event(x: Int, String)");
    invalid(parse_top_item, "action event(Int, x: String)");
    invalid(parse_body_item, "row { on x(a, b: y) => emit hit() }");
    invalid(parse_body_item, "row { on x(..., a) => emit hit() }");
    invalid(parse_body_item, "row { command_context { nope save } }");
}

#[test]
fn ll2_component_contextual_headers_and_top_at() {
    let source = r#"@fret(1)
@story("preview")
component View() {
    state count: Int = 0
    computed next: Int = count + 1
    event changed()
    out value: Int = count
    choreography motion(active) {}
    state()
    computed()
    event()
    out()
    choreography()
}
@mod override View { part main { opacity: 0 } }
"#;
    let p = ok(parse, source);
    let module = ast::Module::cast(p.root()).unwrap();
    let items = module
        .items()
        .map(|it| it.syntax().kind())
        .collect::<Vec<_>>();
    assert_eq!(items, [K::Directive, K::Component, K::ModOverride]);
    let component = module.components().next().unwrap();
    let items = component
        .items()
        .map(|it| it.syntax().kind())
        .collect::<Vec<_>>();
    assert_eq!(
        items,
        [
            K::State,
            K::Computed,
            K::Event,
            K::Out,
            K::Choreo,
            K::Node,
            K::Node,
            K::Node,
            K::Node,
            K::Node
        ]
    );
    expect_code(
        &invalid(parse_top_item, "@mods(\"sample\")"),
        D::InvalidDirective,
    );
}

#[test]
fn node_line_lookahead_attaches_only_at_as_or_open_brace() {
    let source = r#"component View() {
    row &a
        @focus(remember: true)
        as export part root: Skin<Paint>
        @deprecated(note: "use main")
        @theme(apply: dark)
        {
            text("row")
        }
    badge /* opening brace
    */ { text("badge") }
    button
    text("sibling")
}"#;
    let parsed = ok(parse_top_item, source);
    let component = parsed
        .root()
        .children()
        .find_map(ast::Component::cast)
        .unwrap();
    let nodes = component
        .items()
        .filter_map(|item| ast::Node::cast(item.syntax().clone()))
        .collect::<Vec<_>>();
    assert_eq!(nodes.len(), 4);
    assert_eq!(
        nodes[0]
            .directives()
            .map(|dir| dir.builtin().unwrap())
            .collect::<Vec<_>>(),
        [BuiltinDirective::Focus, BuiltinDirective::Theme]
    );
    assert_eq!(nodes[0].parts().next().unwrap().deprecations().count(), 1);
    assert_eq!(nodes[0].items().count(), 1);
    assert!(nodes[1].body().is_some());
    assert!(nodes[2].body().is_none());
    invalid(
        parse_top_item,
        "component View() { button\n(label: \"not attached\") }",
    );
    invalid(parse_top_item, "component View() { button\n&not_attached }");
}

#[test]
fn declaration_suffix_lookahead_preserves_following_directives() {
    let source = r#"@fret(1)
const old: Int = 1
    @deprecated(note: "use new", since: "1", replace_with: "new")
@story("preview")
component Demo(
    value: Int = 1
    @deprecated(note: "unused"),
) {
    computed output: Int
    @deprecated(note: "folded") { value }
    out result: Int
    @deprecated(note: "renamed") = output
    slot rows
    @deprecated(note: "use body")
    { text(value) }
    Item {
        export part title = heading
        @deprecated(note: "new part")
    }
}
@mod override Demo { part title { opacity: 0 } }
"#;
    let parsed = ok(parse, source);
    let root = parsed.root();
    let constant = ast::child::<ast::ConstDecl>(&root).unwrap();
    let suffix = constant.deprecations().next().unwrap();
    assert_eq!(suffix.payload().unwrap().deprecation_fields().count(), 3);
    assert_eq!(
        root.descendants()
            .filter(|node| node.kind() == K::DeclSuffix)
            .count(),
        6
    );
    assert_eq!(
        root.children()
            .filter(|node| matches!(node.kind(), K::Directive | K::ModOverride))
            .count(),
        2
    );
    for source in [
        "const x: Int = 1 @deprecated(since: \"1\")",
        "const x: Int = 1 @deprecated(note: 1)",
        "const x: Int = 1 @deprecated(note: \"a\", since: \"1\", since: \"2\")",
    ] {
        invalid(parse_top_item, source);
    }
}

#[test]
fn choreography_track_continuations_do_not_consume_next_track() {
    let source = r#"component Hud() {
    choreography shift(state)
    {
        from * -> .A | pkg::Modes::B | true
        {
            handoff: .wait_exit
            cue("tone", haptic: .heavy) at 0ms
            &card
            {
                play fade
                    duration: 160ms
                    curve: .ease_out /* comment
                    */ phase: .enter
                    reduced_motion: .keep
                    at 10ms
                transition .bg
                    duration: 40ms
            }
        }
    }
}"#;
    let p = ok(parse_top_item, source);
    let choreo = p.root().descendants().find_map(ast::Choreo::cast).unwrap();
    let edge = choreo.edges().next().unwrap();
    assert!(edge.from().unwrap().is_wildcard());
    assert_eq!(edge.to().unwrap().states().count(), 3);
    let target = edge.targets().next().unwrap();
    let tracks = target.tracks().collect::<Vec<_>>();
    assert_eq!(tracks[0].fields().count(), 4);
    assert_eq!(
        tracks[0].offset().unwrap().value().unwrap().syntax().text(),
        "10ms"
    );
    assert_eq!(tracks[1].property().unwrap().syntax().text(), "bg");
    assert_eq!(tracks[1].fields().count(), 1);
    invalid(
        parse_top_item,
        &source.replace("duration: 40ms", "curve: .linear"),
    );
    invalid(
        parse_top_item,
        &source.replace("duration: 40ms", "duration: 40ms\nduration: 1ms"),
    );
}

#[test]
fn all_seventeen_parenthesized_directives_have_typed_payloads() {
    use DirectiveOwner::*;
    let samples = [
        (
            "@virtual(adapter, row_extent: 24dp, col_extent: 28dp, capacity: 16, overscan: 2, rows: r, cols: c, frozen_rows: 1, frozen_cols: 2, when: active)",
            VirtualFor,
            false,
        ),
        ("@container(axis: .inline)", Node, false),
        (
            "@portal_host(space: .local, clip: .panel, modal: .surface)",
            Node,
            false,
        ),
        ("@portal(to: &host)", Node, false),
        (
            "@anchor_to(&trigger, placement: .bottom, collision: .flip_shift, offscreen: .clamp_rect, behind: .hide)",
            Node,
            false,
        ),
        ("@attach_to(&trigger, route: .context)", Node, false),
        ("@visual_from(&trigger, .hover, .open)", Node, true),
        (
            "@theme(apply: [match style { .Dark => dark, _ => Base }, null])",
            Node,
            true,
        ),
        (
            "@transition(prop: .opacity, duration: 50ms, curve: .ease_out)",
            NodeWhen,
            true,
        ),
        (
            "@animation(frames: fade, duration: 200ms, delay: 16ms, track: \"in\", restart: seq, iterations: 1, direction: .normal, fill: .forwards, phase: .enter, reduced_motion: .reduce)",
            Skin,
            true,
        ),
        (
            "@focus(up: &above, down: .auto, left: .block, right: &next, unavailable: .auto, scope: .trap, remember: true, request: seq)",
            Node,
            false,
        ),
        ("@input_seat(.hud)", Node, false),
        ("@material(mat, params: { glow: 1 })", Mod, true),
        (
            "@shortcut(\"Ctrl+S\", save, route: .local, allow_in_text_input: true)",
            Keymap,
            true,
        ),
        ("@bounded(max: 10)", For, false),
        (
            "@deprecated(note: \"use other\", replace_with: \"Other\", since: \"1\")",
            Declaration,
            false,
        ),
        ("@story(\"preview\")", Module, true),
    ];
    assert_eq!(samples.len(), BuiltinDirective::ALL.len());
    for ((source, owner, standalone), kind) in samples.into_iter().zip(BuiltinDirective::ALL) {
        let parsed = parse_directive(source, owner, standalone);
        assert_lossless(&parsed, source);
        assert!(parsed.is_ok(), "{source}: {:?}", parsed.diagnostics());
        if kind == BuiltinDirective::Deprecated {
            assert!(
                parsed
                    .root()
                    .descendants()
                    .any(|node| node.kind() == K::DeprecatedField)
            );
        } else {
            let directive = parsed
                .root()
                .descendants()
                .find_map(ast::DirectiveAttachment::cast)
                .unwrap();
            assert_eq!(directive.builtin(), Some(kind));
            assert!(directive.payload().is_some());
        }
        let bare = format!("@{}", kind.name());
        let parsed = parse_directive(&bare, owner, standalone);
        assert_lossless(&parsed, &bare);
        assert!(!parsed.is_ok(), "unparenthesized {bare}");
    }
    let source = "@foo(arg: { a: f\"{price:.2}\" })";
    let p = invalid(parse_directive_payload, source);
    let diagnostic = expect_code(&p, D::InvalidDirective);
    assert_eq!(diagnostic.spec_code(), Some("E108"));
    assert_eq!(diagnostic.range, TextRange::new(1, 4));
    assert!(
        p.root()
            .descendants()
            .any(|node| node.kind() == K::RecordExpr)
    );
    assert!(
        !p.root()
            .descendants()
            .any(|node| node.kind() == K::TokenTreeGroup)
    );
}

#[test]
fn directives_enforce_syntactic_sites_and_arguments() {
    for source in [
        "@focus { remember: true }",
        "@theme()",
        "@portal(to: &x, to: &y)",
        "@portal(host: &x)",
        "@animation(frames: bounce, duration: 10ms)",
        "@visual_from(&parent)",
        "@material(params: {}, shader)",
    ] {
        invalid(parse_directive_payload, source);
    }
    for source in [
        "skin A { @focus() }",
        "@mod override A { part x { @portal(to: &p) } }",
    ] {
        let p = invalid(parse_top_item, source);
        assert_eq!(
            expect_code(&p, D::ForbiddenSkinDirective).spec_code(),
            Some("E505")
        );
    }
    ok(
        parse_top_item,
        "keymap Workspace { @shortcut(\"Ctrl+B\", commands::build) }",
    );
    invalid(parse_top_item, "@shortcut(\"Ctrl+B\", commands::build)");
    invalid(parse_body_item, "node @story(\"catalog\")");
    invalid(
        parse_body_item,
        "for x in @virtual(xs, capacity: 1, capacity: 2) { text(x) }",
    );
    invalid(parse_body_item, "for x in @virtual(xs,) { text(x) }");
    ok(
        parse_body_item,
        "for cell, (r, c) in @virtual(model, row_extent: 26dp, col_extent: 18dp, when: ready) { icon(cell) }",
    );
}

#[test]
fn loop_directives_attach_to_the_source_or_an_eager_inner_loop() {
    for (source, directive) in [
        ("for x in @virtual(xs) @virtual(ys) { text(x) }", "virtual"),
        ("for x in xs key x @bounded(max: 1) { text(x) }", "bounded"),
        (
            "for x in @virtual(xs, extent: 1dp) @bounded(max: 1) { text(x) }",
            "bounded",
        ),
        (
            "for x in xs key x { for y in @virtual(ys) @bounded(max: 1) { text(y) } }",
            "bounded",
        ),
        (
            "row { for x in xs key x { text(x) }; for y in ys key y @bounded(max: 1) { text(y) } }",
            "bounded",
        ),
    ] {
        let parsed = invalid(parse_body_item, source);
        let target = expect_code(&parsed, D::InvalidDirectiveTarget);
        let start = source.rfind(directive).unwrap();
        assert_eq!(
            target.range,
            TextRange::new(start as u32, (start + directive.len()) as u32)
        );
    }
    let parsed = ok(
        parse_body_item,
        "for row in rows key row.id {\nfor col in row key col.id\n@bounded(max: 10)\n{ text(col) }\n}",
    );
    let outer = ast::child::<ast::ForNode>(&parsed.root()).unwrap();
    assert_eq!(outer.directives().count(), 0);
    let inner = ast::child::<ast::ForNode>(outer.body().unwrap().syntax()).unwrap();
    let directive = inner.directives().next().unwrap();
    assert_eq!(directive.builtin(), Some(BuiltinDirective::Bounded));
}

#[test]
fn components_places_slots_and_handlers_have_typed_roles() {
    let source = r#"component PropsExample<T>(
    title: String,
    inout! item: T,
    inout selection: T? = null,
    ...root: Props<Layout, Paint>,
) wraps headless::Example {
    provide ctx::label: title
    provide ctx::item <=> item
    provide ctx::selection <=>? selection ?? null
    consume inout ctx::selection as current: T? = null
    slot rows(anchor: true, part: cell, handle: &row, item: item) { text(item) }
    col(...root, skin: Base) as export part outer = inner: Skin<Paint> {
        override part title { pad: 0 }
        export part row_label = inner_label: Skin<Typography>
        @focus(remember: true)
        fill cells(item: row, relay: true) { text(row) }
        fill ignored(_)
        on touch(value: touched, ...) => {
            let (a, b) = touched
            if let .Some(value) = a {
                set current[choice + 1].value = value
                emit write_intent(selection ?? current, value)
            } else if b { emit reset() } else { emit fallback() }
            match touched {
                .Pair(first, second) => { emit update(first, second) }
                _ => set current = null;
            }
        }
        if let .Some(value) = selection
        { text(value) }
        else
        { text("empty") }
        match selection {
            .Some(val) => { text(val) }
            _ => { icon(.empty) }
        }
    }
}"#;
    let parsed = ok(parse_top_item, source);
    let component = parsed
        .root()
        .children()
        .find_map(ast::Component::cast)
        .unwrap();
    assert_eq!(
        component
            .parameters()
            .unwrap()
            .parameters()
            .map(|param| param.mode())
            .collect::<Vec<_>>(),
        [
            ParamMode::Input,
            ParamMode::RequiredInout,
            ParamMode::Inout,
            ParamMode::RootProps
        ]
    );
    let root = component.syntax();
    assert_eq!(
        root.descendants()
            .filter_map(ast::Provide::cast)
            .map(|provide| provide.binding_mode())
            .collect::<Vec<_>>(),
        [
            Some(BindingMode::Read),
            Some(BindingMode::Write),
            Some(BindingMode::Forward),
        ]
    );
    let slots = root.descendants().find_map(ast::Slot::cast).unwrap();
    assert_eq!(slots.arguments().unwrap().arguments().count(), 4);
    let fill = root.descendants().find_map(ast::FillSlot::cast).unwrap();
    assert_eq!(fill.arguments().filter(|a| a.is_relay()).count(), 1);
    let write = root
        .descendants()
        .filter_map(ast::EmitOp::cast)
        .find(|op| op.channel_target().is_some())
        .unwrap();
    assert_eq!(write.channel_target().unwrap().places().count(), 2);
    assert_eq!(write.write_value().unwrap().syntax().text(), "value");
    assert!(
        root.descendants()
            .any(|node| node.kind() == K::MatchHandler)
    );
    assert!(root.descendants().any(|node| node.kind() == K::MatchNode));
    assert!(root.descendants().any(|node| node.kind() == K::ElseHandler));
    assert!(root.descendants().any(|node| node.kind() == K::ElseNode));
    let p = invalid(parse_top_item, "component C(inout! value: Int = 1) {}");
    assert_eq!(
        expect_code(&p, D::DefaultOnRequiredInout).spec_code(),
        Some("E414")
    );
    for source in [
        "slot row(item)",
        "row { fill cell(item: x, y) }",
        "row { fill cell(item: true) }",
        "row { text(\"first\"); on press => emit save() }",
        "row { export part title }",
    ] {
        invalid(parse_body_item, source);
    }
}

#[test]
fn bare_if_let_wildcards_report_e206() {
    for source in [
        "if let _ = v { node }",
        "row { on press => { if let _ = v { emit save() } } }",
    ] {
        let parsed = invalid(parse_body_item, source);
        let [diagnostic] = parsed.diagnostics() else {
            panic!("{source:?}: {:?}", parsed.diagnostics());
        };
        assert_eq!(diagnostic.code, D::WildcardLetPattern);
        assert_eq!(diagnostic.spec_code(), Some("E206"));
        let wildcard = source.find('_').unwrap() as u32;
        assert_eq!(diagnostic.range, TextRange::new(wildcard, wildcard + 1));
    }
    ok(parse_body_item, "if let .Some(_) = v { node }");
}

#[test]
fn record_context_and_explicit_spreads() {
    let Expr::Record(record) = expression("{ ...base, new_key: [1, ...values, 2] }") else {
        panic!("expected record")
    };
    assert!(matches!(
        record.items().next().unwrap(),
        ast::RecordEntry::Spread(_)
    ));
    let Expr::List(list) = record.fields().next().unwrap().value().unwrap() else {
        panic!("expected list")
    };
    assert!(matches!(
        list.items().nth(1).unwrap(),
        ast::ListItem::Spread(_)
    ));
    assert!(matches!(expression("(1, 2,)"), Expr::Tuple(_)));
    assert!(matches!(expression("(1)"), Expr::Group(_)));
    for source in [
        "{ x }",
        "{ a: 8dp 16dp }",
        "(x,)",
        "...x",
        "Call(...x)",
        "a recover b",
        "x := 4",
    ] {
        invalid(parse_expr, source);
    }
    for source in [
        "if { flag: true } { row }",
        "if flag ? value : { field: 1 } { row }",
        "match { field: 1 } { _ => { row } }",
        "for x in { all: xs } key x { row }",
    ] {
        invalid(parse_body_item, source);
    }
    for source in [
        "if ({ flag: true }).flag { row }",
        "if flag ? other : ({ field: 1 }).field { row }",
        "if test({ flag: true }) { row }",
        "for x in [ { all: xs } ] key x { row }",
    ] {
        ok(parse_body_item, source);
    }
}

#[test]
fn duplicate_binders_carry_both_source_ranges() {
    for source in [
        "let (x, (y, x)) = pair",
        "for (x, y), x in rows key x { text(x) }",
        "box { on change(x, x) => emit save() }",
        "if let .Pair(left: x, right: x) = value { text(x) }",
    ] {
        let parsed = invalid(parse_body_item, source);
        let duplicate = expect_code(&parsed, D::DuplicateBinding);
        assert_eq!(duplicate.spec_code(), Some("E207"));
        assert_eq!(
            &source[duplicate.range.start as usize..duplicate.range.end as usize],
            "x"
        );
        let [first] = duplicate.related.as_slice() else {
            panic!("missing first binding")
        };
        assert_eq!(&source[first.start as usize..first.end as usize], "x");
        assert!(first.start < duplicate.range.start);
    }
}

#[test]
fn standalone_selectors_keep_single_node_shape() {
    for source in [
        "pkg::Button::part(label).primary:hover",
        "&item::part(label)[selected=true]",
        ".primary:is(.hot,:hover)",
    ] {
        let p = ok(parse_selector, source);
        assert!(p.root().children().any(|node| node.kind() == K::Selector));
    }
    for source in [
        ".primary .secondary",
        ".primary > .secondary",
        ".primary ~ .secondary",
        ".primary:has(.secondary)",
    ] {
        invalid(parse_selector, source);
    }
}

#[test]
fn contextual_prefixes_can_also_be_names_and_properties() {
    let source = r#"@fret(1)
extern readonly: String
extern readonly secret: String
extern secret readonly: String
component C(inout: Int, inout inout_value: Int) {
    consume inout as first
    consume inout::item as second
    consume inout inout::item as third
}
skin Any {
    part: .fill
    when: true
    let: false
    part child { when .hover { when: false } }
}
keyframes pulse { from { emit: 1; emit ping() } }
"#;
    let parsed = ok(parse, source);
    let root = parsed.root();
    let externs = ast::children::<ast::Extern>(&root).collect::<Vec<_>>();
    assert!(!externs[0].is_readonly());
    assert_eq!(externs[0].name().unwrap().syntax().text(), "readonly");
    assert!(externs[1].is_readonly() && !externs[1].is_secret());
    assert!(externs[2].is_secret() && !externs[2].is_readonly());
    let component = ast::child::<ast::Component>(&root).unwrap();
    assert_eq!(
        component
            .parameters()
            .unwrap()
            .parameters()
            .map(|param| param.mode())
            .collect::<Vec<_>>(),
        [ParamMode::Input, ParamMode::Inout]
    );
    let context = root
        .descendants()
        .filter_map(ast::Consume::cast)
        .collect::<Vec<_>>();
    assert!(!context[0].is_inout() && !context[1].is_inout() && context[2].is_inout());
    assert_eq!(context[1].context().unwrap().syntax().text(), "inout::item");
    assert_eq!(
        root.descendants()
            .filter(|node| node.kind() == K::Property)
            .count(),
        5
    );
    let parsed = ok(parse_type, "(Secret<U?>)?");
    let ty = parsed
        .root()
        .children()
        .find_map(ast::TypeExpr::cast)
        .unwrap();
    assert!(ty.is_nullable());
    assert!(!ty.grouping().unwrap().inner().unwrap().is_nullable());
}

#[test]
fn all_builtins_attach_through_the_module_entry_point() {
    let source = r#"@fret(1)
@story("sample")
component Preview(value: Number @deprecated(note: "use energy")) {
    grid &board @container(axis: .size) @portal_host(space: .local, clip: .panel, modal: .local)
        @focus(scope: .trap) @input_seat(.hud) @theme(apply: Game) {
        button &trigger @transition(prop: .opacity, duration: 30ms) @attach_to(&board) {
            @material(glow, params: { value: value })
        }
        popup &menu @portal(to: &board) @anchor_to(&trigger, placement: .bottom)
            @visual_from(&trigger, .hover) @animation(frames: fade, duration: 100ms, track: "show") {}
        for row in @virtual(rows, extent: 20dp) {
            for cell in row key cell.id @bounded(max: 8) { text(cell.label) }
        }
    }
}
keymap Preview { @shortcut("Ctrl+S", save) }
"#;
    let parsed = ok(parse, source);
    let root = parsed.root();
    let directives = root
        .descendants()
        .filter_map(ast::DirectiveAttachment::cast)
        .filter_map(|directive| directive.builtin())
        .collect::<std::collections::HashSet<_>>();
    for kind in BuiltinDirective::ALL {
        if kind == BuiltinDirective::Deprecated {
            assert!(root.descendants().any(|node| node.kind() == K::DeclSuffix));
        } else {
            assert!(directives.contains(&kind), "{kind:?} is missing");
        }
    }
}
