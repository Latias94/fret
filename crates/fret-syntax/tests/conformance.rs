use fret_syntax::*;
// Frozen specification fixture includes all nine component proofs and the
// four document-hygiene checks from the executable reference grammar.
const SPEC: &str = include_str!("fixtures/native-spec.md");
fn proof_section() -> &'static str {
    SPEC.split_once("## 5. Real-Component Equivalence Proofs\n")
        .unwrap()
        .1
        .split_once("## 6.")
        .unwrap()
        .0
}
#[test]
fn components() {
    let section = proof_section();
    let mut blocks = section.split("\n```fret\n");
    let mut prefix = blocks.next().unwrap();
    let mut count = 0;
    for block in blocks {
        let name = prefix.trim_end().lines().last().unwrap();
        assert!(name.starts_with('`') && name.contains(".fret`"), "{name}");
        let (source, rest) = block.split_once("\n```").unwrap();
        // The original oracle includes the newline before the closing fence.
        let source = &block[..source.len() + 1];
        check(name, source, parse, true);
        count += 1;
        prefix = rest;
    }
    assert_eq!(count, 9);
}
#[test]
fn document_hygiene() {
    assert!(SPEC.starts_with("# The Native `.fret` Language Specification\n"));
    assert!(!SPEC.contains('\u{00b7}'));
    let word_or_dot = |c: char| c.is_alphanumeric() || c == '_' || c == '.';
    for revision in ["1.0", "0.x", "0.X"] {
        for (offset, _) in SPEC.match_indices(revision) {
            assert!(
                SPEC[..offset].chars().next_back().is_some_and(word_or_dot)
                    || SPEC[offset + revision.len()..]
                        .chars()
                        .next()
                        .is_some_and(word_or_dot),
                "legacy revision spelling at {offset}"
            );
        }
    }
    for line in proof_section().lines() {
        for (_, remainder) in line.match_indices("&\"").map(|(i, _)| (i, &line[i + 2..])) {
            assert!(
                !remainder
                    .split_once('"')
                    .is_some_and(|(handle, _)| !handle.is_empty()),
                "quoted handle: {line}"
            );
        }
    }
}
#[test]
fn positive() {
    check("path", "font.size-2xs", parse_token_path, true);
    check("path", "font.size-2xl", parse_token_path, true);
    check("path", "font.size-2xs.extra", parse_token_path, true);
    check("path", "font.size-2e-3", parse_token_path, true);
    check("expr", "$(app::font.size-2xs)-1px", parse_expr, true);
    check("expr", "$(app::space[\"2xs\"])", parse_expr, true);
    check(
        "body_item",
        "slot trigger(merge: true, part: dirty-indicator)",
        parse_body_item,
        true,
    );
    check(
        "body_item",
        "slot prefix(relay: true) @branch(\"hold-prefix\")",
        parse_body_item,
        true,
    );
    check(
        "top",
        "export recipe ButtonSize(size: [\"xs\", \"sm\"]) { (\"xs\") { style (.a) { padding-inline: $(space.sm); } } }",
        parse_top_item,
        true,
    );
    check(
        "body_item",
        "consume \"theme.accent\" as accent: Color = #fff @inout()",
        parse_body_item,
        true,
    );
    check("expr", "f\"{{x}} {a ? b : c:.2}\"", parse_expr, true);
    check(
        "body_item",
        "@unknown($(app::space.md), { a: 1 }) { box {} }",
        parse_body_item,
        true,
    );
    check(
        "body_item",
        "on click => emit save()",
        parse_body_item,
        true,
    );
    check(
        "body_item",
        "app::Button &save_button(label: \"Save\") ...{ class: \"primary\"; } {}",
        parse_body_item,
        true,
    );
    check(
        "body_item",
        "box { if (true) { box {}; }\nelse { text {} }; }",
        parse_body_item,
        true,
    );
    check(
        "body_item",
        "box { command-context { mode: null; mask color; } }",
        parse_body_item,
        true,
    );
    check(
        "body_item",
        "for row @virtual(adapter: \"rows\", capacity: 32, overscan: 4) { box {} }",
        parse_body_item,
        true,
    );
    check(
        "body_item",
        "value <=> rows[15].label using change",
        parse_body_item,
        true,
    );
    check("expr", "50 % 2 + 1e-3px", parse_expr, true);
    check("expr", "18446744073709551615u64", parse_expr, true);
    check(
        "expr",
        "match (x) { true => null, _ => false, }",
        parse_expr,
        true,
    );
    check(
        "selector",
        "app::Dialog::part(primary):hover:not(.disabled)",
        parse_selector,
        true,
    );
    check("type_expr", "List<Map<Number?>>?", parse_type, true);
    check("body_item", "width: (a ? b\n: c)", parse_body_item, true);
    check("expr", "r##\"a\n{b}\"##", parse_expr, true);
    check(
        "body_item",
        "@unknown(f\"{match (x) { true => 2, _ => 3 }}\", $(a.b))",
        parse_body_item,
        true,
    );
    check(
        "body_item",
        "box { /* outer /* nested */ outer */ width: 2px; }",
        parse_body_item,
        true,
    );
    check(
        "body_item",
        "box @animation(track: \"x\", frames: \"fade\", duration: 400ms, curve: \"linear\") {}",
        parse_body_item,
        true,
    );
    check(
        "top",
        "keymap Keys { @shortcut(\"Ctrl+S\", save); }",
        parse_top_item,
        true,
    );
    check(
        "top",
        "keyframes fade { from { opacity: 0; } 100% { opacity: 1; emit save(); } }",
        parse_top_item,
        true,
    );
    check(
        "body_item",
        "box { if (true) {}\nelse-color: #fff; }",
        parse_body_item,
        true,
    );
    check(
        "body_item",
        "box { if (true) {} else: false; }",
        parse_body_item,
        true,
    );
    check(
        "body_item",
        "box { command-context { mask-color: null; mask: false; mask color; } }",
        parse_body_item,
        true,
    );
}
#[test]
fn negative() {
    check(
        "body_item",
        "width: a ? b\nheight: c",
        parse_body_item,
        false,
    );
    check("body_item", "width: base\n-delta", parse_body_item, false);
    check("body_item", "if { box {} }", parse_body_item, false);
    check("expr", "50%2", parse_expr, false);
    check("expr", "#abcg", parse_expr, false);
    check("expr", "x < y < z", parse_expr, false);
    check("selector", ".a:not(:is(.b))", parse_selector, false);
    check(
        "selector",
        "Dialog:hover::part(primary)",
        parse_selector,
        false,
    );
    check("body_item", "value <=> rows[1.5]", parse_body_item, false);
    check("expr", "2xs", parse_expr, false);
    check("expr", "18446744073709551616u64", parse_expr, false);
    check("expr", "1e2u64", parse_expr, false);
    check("expr", "null()", parse_expr, false);
    check("expr", "true::foo", parse_expr, false);
    check("expr", "f\"{a + :.2}\"", parse_expr, false);
    check("expr", "f\"{x:.19}\"", parse_expr, false);
    check("expr", "f\"{a ? b:.2}\"", parse_expr, false);
    check("body_item", "value <=> rows[1e2]", parse_body_item, false);
    check("body_item", "value <=> rows[-1]", parse_body_item, false);
    check(
        "body_item",
        "value <=> rows[18446744073709551616]",
        parse_body_item,
        false,
    );
    check("path", "font.size-2xs%", parse_token_path, false);
    check("path", "font.size- 2xs", parse_token_path, false);
    check("body_item", "box &\"old-id\" {}", parse_body_item, false);
    check(
        "body_item",
        "command-context { x: null; }",
        parse_body_item,
        false,
    );
    check(
        "body_item",
        "box { if (true) {}; else {} }",
        parse_body_item,
        false,
    );
    check(
        "body_item",
        "slot trigger(merge: true, anchor: true) {}",
        parse_body_item,
        false,
    );
    check(
        "body_item",
        "slot prefix(relay: true) {}",
        parse_body_item,
        false,
    );
    check(
        "body_item",
        "for row in (rows) key (row.id) @virtual(adapter: \"rows\", capacity: 3, overscan: 1) {}",
        parse_body_item,
        false,
    );
    check(
        "body_item",
        "for row @virtual(adapter: \"rows\", capacity: 2, overscan: 2) {}",
        parse_body_item,
        false,
    );
    check(
        "body_item",
        "box @virtual(adapter: \"rows\", unknown: true) {}",
        parse_body_item,
        false,
    );
    check(
        "body_item",
        "box @animation(track: \"x\", frames: \"fade\", duration: 1s, curve: \"linear\", fill: \"bad\") {}",
        parse_body_item,
        false,
    );
    check(
        "body_item",
        "@unknown($(a.b) { a: 1 }) ]",
        parse_body_item,
        false,
    );
    check("selector", ".a .b", parse_selector, false);
    check("expr", "\"\\u{D800}\"", parse_expr, false);
    check("expr", "r#\"unclosed\"", parse_expr, false);
    check("module", "@ fret(1)\n", parse, false);
    check(
        "body_item",
        "value <=> rows[1] using unknown",
        parse_body_item,
        false,
    );
    check("selector", "& handle", parse_selector, false);
}
fn check(name: &str, source: &str, parser: fn(&str) -> Parse, valid: bool) {
    let p = parser(source);
    assert_eq!(p.root().text(), source);
    assert_eq!(
        p.is_ok(),
        valid,
        "{name}: {source}
{:?}",
        p.diagnostics()
    );
}

#[test]
fn expression_shapes() {
    use ast::{AstNode, BinaryExpr, Expr};
    fn expression(source: &str) -> Expr {
        let parsed = parse_expr(source);
        assert!(parsed.is_ok(), "{:?}", parsed.diagnostics());
        ast::child(&parsed.root()).unwrap()
    }
    fn operands(expr: Expr) -> Vec<Expr> {
        BinaryExpr::cast(expr.syntax().clone())
            .unwrap()
            .operands()
            .collect()
    }
    let left = operands(expression("a - b - c"));
    assert_eq!(left[0].syntax().kind(), SyntaxKind::BinaryExpr);
    assert_eq!(left[0].syntax().text(), "a - b");
    assert_eq!(left[1].syntax().text(), "c");
    let right = operands(expression("a ?? b ?? c"));
    assert_eq!(right[0].syntax().text(), "a");
    assert_eq!(right[1].syntax().kind(), SyntaxKind::BinaryExpr);
    assert_eq!(right[1].syntax().text(), "b ?? c");
    let query = operands(expression("$(app::font.size-2xs)-1px"));
    assert_eq!(query[0].syntax().kind(), SyntaxKind::Query);
    assert_eq!(query[0].syntax().text(), "$(app::font.size-2xs)");
    assert_eq!(query[1].syntax().text(), "1px");
    let format = expression("f\"{a ? b : c:.2}\"");
    let interpolation = format
        .syntax()
        .children()
        .find(|n| n.kind() == SyntaxKind::Interpolation)
        .unwrap();
    assert_eq!(
        interpolation.children().next().unwrap().kind(),
        SyntaxKind::TernaryExpr
    );
    assert_eq!(
        ast::token(&interpolation, SyntaxKind::FmtPrecision)
            .unwrap()
            .text(),
        ".2"
    );
}
