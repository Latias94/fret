use fret_syntax::*;
const SPEC: &str = include_str!("../../../docs/fret-language-spec.md");
fn proof_section() -> &'static str {
    SPEC.split_once("## 5. Normative examples\n")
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
        let (source, rest) = block.split_once("\n```").unwrap();
        // The original oracle includes the newline before the closing fence.
        let source = &block[..source.len() + 1];
        check(name, source, parse, true);
        count += 1;
        prefix = rest;
    }
    assert_eq!(count, 5);
}
#[test]
fn document_hygiene() {
    assert!(SPEC.starts_with("# The `.fret` language specification\n"));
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
        "slot trigger(anchor: true, part: \"dirty-indicator\")",
        parse_body_item,
        true,
    );
    check(
        "body_item",
        "slot prefix(relay: true) @key(\"hold-prefix\")",
        parse_body_item,
        true,
    );
    check(
        "top",
        "export enum ButtonSize { xs, sm, Custom(Int) }",
        parse_top_item,
        true,
    );
    check(
        "body_item",
        "consume inout \"theme.accent\" as accent: Color = #fff",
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
        "app::Button &save_button(label: \"Save\") ...root { class: \"primary\"; }",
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
    // UINT is a spelling predicate. The linker checks writable channel width.
    check(
        "body_item",
        "value <=> rows[18446744073709551616]",
        parse_body_item,
        true,
    );
    check("expr", "18446744073709551615u64", parse_expr, true);
    check(
        "expr",
        "match (x) { true => null, _ => false, }",
        parse_expr,
        true,
    );
    check(
        "signed minimum expression and case",
        "match (-9223372036854775808) { -9223372036854775808 => true, _ => false }",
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
    check("expr", "a | b", parse_expr, false);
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
        "slot trigger(handle: missing_anchor) {}",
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
    assert_leaves(&p, source);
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
    let recovery = operands(expression("a ?? b recover c recover d"));
    assert_eq!(recovery[0].syntax().text(), "a ?? b");
    assert_eq!(recovery[1].syntax().text(), "c recover d");
    let conditional = expression("a recover b ? c : d");
    assert_eq!(conditional.syntax().kind(), SyntaxKind::TernaryExpr);
    assert_eq!(
        conditional.syntax().children().next().unwrap().text(),
        "a recover b"
    );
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

#[test]
fn match_node_patterns_are_soft_through_the_arrow() {
    use ast::{AstNode, MatchNode};

    let source = include_str!("fixtures/multiline_match_node.fret");
    for source in [source.to_owned(), source.replace('\n', "\r\n")] {
        let parsed = parse(&source);
        assert_leaves(&parsed, &source);
        assert!(parsed.is_ok(), "{:?}", parsed.diagnostics());
        let matched = parsed
            .root()
            .descendants()
            .find_map(MatchNode::cast)
            .unwrap();
        let arms: Vec<_> = matched.arms().collect();
        assert_eq!(arms.len(), 2);
        assert_eq!(arms[0].items().count(), 2);
        let pattern = arms[0].pattern().unwrap();
        assert_eq!(
            pattern
                .cases()
                .map(|case| case.syntax().text().to_owned())
                .collect::<Vec<_>>(),
            ["Status::Pending", "Status::Running"]
        );
    }

    for source in [
        "match (status) { Status::Pending || Status::Running => {} }",
        "match (status) { _ =>\n{} }",
        "match (status) { _ => { width: 1px +\n2px } }",
    ] {
        check("node arm hard boundary", source, parse_body_item, false);
    }
}

#[test]
fn revision_envelope_and_token_tree() {
    use SyntaxKind as K;
    for source in [
        "@fret(1)",
        "\u{feff} // lead\r\n@fret(1) /* tail */\r\n",
        "@fret(1) /*\n*/ template T {}",
    ] {
        check("header", source, parse, true);
        assert_eq!(parse(source).revision(), Some("1"));
    }
    for source in [
        "",
        "template T {}",
        "@fret (1)",
        "@fret( 1)",
        "@fret(01)",
        "@fret(-1)",
        "@fret(1.0)",
        "@fret\n(1)",
        "@fret(1) template T {}",
        "@fret(1)\n@fret(1)",
    ] {
        check("header", source, parse, false);
    }
    for revision in ["0", "2", "99999999999999999999999"] {
        let source = format!(
            "\u{feff}@fret({revision})\r\nfuture [50%2 {{ f\"{{x:.2 /* }} */}}\" $(a.b) }}]"
        );
        let p = parse(&source);
        assert_eq!(p.revision(), Some(revision));
        assert_eq!(p.root().kind(), K::TokenTree);
        assert_eq!(p.diagnostics().len(), 1, "{:?}", p.diagnostics());
        assert_eq!(
            p.diagnostics()[0].code,
            DiagnosticCode::UnsupportedGrammarRevision
        );
        assert!(p.root().descendants().any(|n| n.kind() == K::FormatTree));
        assert!(
            p.root()
                .descendants()
                .any(|n| n.kind() == K::TokenTreeGroup && n.text().starts_with('['))
        );
        assert_eq!(p.root().green(), index_token_tree(&source).root().green());
        assert_leaves(&p, &source);
    }
    let repeated = parse("@fret(1)\n@fret(1)");
    assert_eq!(
        repeated.diagnostics()[0].code,
        DiagnosticCode::RepeatedHeader
    );
    assert_eq!(repeated.diagnostics()[0].range, TextRange::new(9, 14));
    let diagnostic = parse_bytes(b"@fret(1)\n\xff").unwrap_err();
    assert_eq!(diagnostic.code, DiagnosticCode::InvalidUtf8);
    assert_eq!(diagnostic.range, TextRange::new(9, 10));
    for source in ["@fret(2)\n[({", "@fret(2)\nf\"{x", "@fret(2)\n]}"] {
        check("unknown malformed", source, parse, false);
    }
}

#[test]
fn forbidden_controls_in_all_modes() {
    for (code, chars) in [
        (
            DiagnosticCode::BidiControlCharacter,
            vec![
                '\u{061c}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202e}', '\u{2066}', '\u{2069}',
            ],
        ),
        (
            DiagnosticCode::ZeroWidthControlCharacter,
            vec!['\u{200b}', '\u{200c}', '\u{200d}', '\u{2060}', '\u{feff}'],
        ),
        (
            DiagnosticCode::ControlCharacter,
            vec![
                '\0', '\u{000b}', '\u{001f}', '\u{007f}', '\u{0085}', '\u{009f}',
            ],
        ),
    ] {
        for ch in chars {
            for (prefix, suffix) in [
                ("", ""),
                ("// ", "\n"),
                ("/// ", "\n"),
                ("/* ", " */"),
                ("r#\"", "\"#"),
                ("\"", "\""),
                ("f\"", "\""),
                ("f\"{x ", "}\""),
                ("f\"{x:.2 /* ", " */}\""),
            ] {
                let source = format!("@fret(2)\n{prefix}{ch}{suffix}");
                let p = parse(&source);
                let start = ("@fret(2)\n".len() + prefix.len()) as u32;
                assert!(
                    p.diagnostics().iter().any(|d| d.code == code
                        && d.range == TextRange::new(start, start + ch.len_utf8() as u32)),
                    "{source:?}: {:?}",
                    p.diagnostics()
                );
                assert_leaves(&p, &source);
            }
        }
    }
    check(
        "escaped control",
        "\"\\u{202e}\\u{0}\\u{feff}\"",
        parse_expr,
        true,
    );
}

#[test]
fn candidate_partition_and_operators() {
    use SyntaxKind as K;
    for (source, expected) in [
        (
            "$(font.size-2xs)",
            vec![
                (K::QueryOpen, "$("),
                (K::Ident, "font"),
                (K::Dot, "."),
                (K::Ident, "size"),
                (K::Minus, "-"),
                (K::NumCandidate, "2xs"),
                (K::RParen, ")"),
            ],
        ),
        (
            "$(k-2.foo)",
            vec![
                (K::QueryOpen, "$("),
                (K::Ident, "k"),
                (K::Minus, "-"),
                (K::NumCandidate, "2"),
                (K::Dot, "."),
                (K::Ident, "foo"),
                (K::RParen, ")"),
            ],
        ),
        (
            "$(k-1e-2)",
            vec![
                (K::QueryOpen, "$("),
                (K::Ident, "k"),
                (K::Minus, "-"),
                (K::NumCandidate, "1e"),
                (K::Minus, "-"),
                (K::NumCandidate, "2"),
                (K::RParen, ")"),
            ],
        ),
    ] {
        let p = parse_expr(source);
        assert!(p.is_ok(), "{:?}", p.diagnostics());
        let leaves = assert_leaves(&p, source);
        assert_eq!(
            leaves
                .iter()
                .map(|t| (t.kind(), t.text()))
                .collect::<Vec<_>>(),
            expected
        );
    }
    let source = "@fret(1)\ntemplate T { param rows: List<List<Int>>=[]\n if (a>=b) {} }";
    let p = parse(source);
    assert!(p.is_ok(), "{:?}", p.diagnostics());
    let leaves = assert_leaves(&p, source);
    let kinds = leaves.iter().map(|t| t.kind()).collect::<Vec<_>>();
    assert!(kinds.windows(3).any(|w| w == [K::Gt, K::Gt, K::Eq]));
    assert!(kinds.contains(&K::Ge));
    let lexed = lexer::lex("| || <=>? <=> -> => 50%2 1e-2ms", ParseLimits::default());
    assert!(lexed.diagnostics.is_empty());
    assert_eq!(
        lexed
            .tokens
            .iter()
            .filter(|t| !t.kind.is_trivia() && t.kind != K::Eof)
            .map(|t| t.kind)
            .collect::<Vec<_>>(),
        [
            K::Pipe,
            K::Or,
            K::BindForward,
            K::Bind,
            K::ThinArrow,
            K::Arrow,
            K::NumCandidate,
            K::NumCandidate
        ]
    );
}

#[test]
fn key_sliced_numeric_candidates_keep_frozen_checkpoints_across_edits() {
    use SyntaxKind as K;

    fn check_candidate(parsed: &Parse, raw: &str, parts: &[(K, &str)]) {
        let source = parsed.source();
        let start = source.find(raw).unwrap() as u32;
        let span = TextRange::new(start, start + raw.len() as u32);
        let frozen = index_token_tree(source);
        assert!(frozen.is_ok(), "{:?}", frozen.diagnostics());
        let frozen_leaves = assert_leaves(&frozen, source);
        let index = frozen_leaves
            .iter()
            .position(|leaf| leaf.range() == span)
            .unwrap();
        assert_eq!(frozen_leaves[index].kind(), K::NumCandidate);
        assert_eq!(parsed.checkpoints(), frozen.checkpoints());
        let points = parsed.checkpoints();
        let boundary = points
            .iter()
            .position(|point| point.offset == start)
            .unwrap();
        assert_eq!(points[boundary].token_index, index);
        assert_eq!(points[boundary + 1].offset, span.end);
        assert_eq!(points[boundary + 1].token_index, index + 1);

        assert!(parsed.is_ok(), "{:?}", parsed.diagnostics());
        let leaves = assert_leaves(parsed, source);
        assert_eq!(
            leaves
                .iter()
                .filter(|leaf| (span.start..span.end).contains(&leaf.range().start))
                .map(|leaf| (leaf.kind(), leaf.text()))
                .collect::<Vec<_>>(),
            parts
        );
    }

    fn height(parsed: &Parse) -> SyntaxNode {
        parsed
            .root()
            .descendants()
            .find(|node| node.kind() == K::Property && node.text().starts_with("height:"))
            .unwrap()
    }

    let source = "@fret(1)\ntemplate Main {\n    box {\n        width: $(k-2.foo)\n        height: 16px\n    }\n}\n";
    let mut parsed = parse(source);
    check_candidate(
        &parsed,
        "2.foo",
        &[(K::NumCandidate, "2"), (K::Dot, "."), (K::Ident, "foo")],
    );
    for (old, replacement, raw, parts) in [
        (
            "foo",
            "panel",
            "2.panel",
            [(K::NumCandidate, "2"), (K::Dot, "."), (K::Ident, "panel")],
        ),
        (
            "2.panel",
            "1e-2",
            "1e-2",
            [
                (K::NumCandidate, "1e"),
                (K::Minus, "-"),
                (K::NumCandidate, "2"),
            ],
        ),
        (
            "e-2",
            "e-37",
            "1e-37",
            [
                (K::NumCandidate, "1e"),
                (K::Minus, "-"),
                (K::NumCandidate, "37"),
            ],
        ),
    ] {
        let start = parsed.source().find(old).unwrap();
        let end = start + old.len();
        let mut expected = parsed.source().to_owned();
        expected.replace_range(start..end, replacement);
        let incremental = reparse_incremental(
            &parsed,
            TextEdit {
                range: TextRange::new(start as u32, end as u32),
                replacement: replacement.into(),
            },
        );
        let cold = parse(&expected);
        assert_eq!(incremental.root().green(), cold.root().green());
        assert_eq!(incremental.diagnostics(), cold.diagnostics());
        assert_eq!(incremental.checkpoints(), cold.checkpoints());
        check_candidate(&incremental, raw, &parts);
        assert!(std::sync::Arc::ptr_eq(
            height(&parsed).green(),
            height(&incremental).green()
        ));
        parsed = incremental;
    }
}

#[test]
fn motion_track_distinguishes_quoted_subjects_and_bare_phases() {
    let parse_track = |track: &str| {
        let source = format!(
            "template Main {{ let enter = \"exit\"; choreography flow(status) {{ from Hidden -> Open {{ &panel {{ {track} }} }} }} }}"
        );
        let parsed = parse_top_item(&source);
        assert_leaves(&parsed, &source);
        parsed
    };
    for track in [
        r#"play "fade" duration: 120ms curve: "linear" phase: enter"#,
        r#"play "fx::fade" phase: exit curve: "linear" duration: 120ms at 2ms"#,
        r##"play r#"fx::fade"# duration: 120ms curve: "linear""##,
        r#"transition opacity duration: 120ms curve: "linear" phase: enter"#,
    ] {
        let parsed = parse_track(track);
        assert!(parsed.is_ok(), "{track}: {:?}", parsed.diagnostics());
        assert_eq!(
            parsed
                .root()
                .descendants()
                .filter(|node| node.kind() == SyntaxKind::Track)
                .count(),
            1
        );
    }
    for subject in ["fade", "fx::fade"] {
        let track = format!(r#"play {subject} duration: 120ms curve: "linear""#);
        assert_eq!(
            parse_track(&track).diagnostics()[0].message,
            "expected string"
        );
    }
    for phase in [
        r#""enter""#,
        "(enter)",
        "enter ?? exit",
        "fx::enter",
        "Enter",
    ] {
        let track = format!(r#"play "fade" duration: 120ms curve: "linear" phase: {phase}"#);
        let parsed = parse_track(&track);
        let [diagnostic] = parsed.diagnostics() else {
            panic!("{track}: {:?}", parsed.diagnostics());
        };
        assert_eq!(diagnostic.message, "expected enter or exit phase");
        assert_eq!(
            &parsed.source()[diagnostic.range.start as usize..diagnostic.range.end as usize],
            phase
        );
    }
}

#[test]
fn predictive_successors() {
    for (parser, valid, invalid) in [
        (
            parse_top_item as fn(&str) -> Parse,
            "export import \"a.fret\" as style",
            "export state x: Int = 1",
        ),
        (
            parse_top_item,
            "export enum T { A, B(Int), }",
            "export enum T { A(Int, Bool) }",
        ),
        (
            parse_top_item,
            "export struct T { a: Int = 1, }",
            "export struct T { a Int }",
        ),
        (
            parse_top_item,
            "export theme dark { export style (.a) {} }",
            "theme dark { export import \"a\" }",
        ),
        (
            parse_top_item,
            "layer overrides { export style (.a) {} }",
            "layer unlayered {}",
        ),
        (
            parse_top_item,
            "style layer base (.a) { .b {} :hover {} [x=-2px] {} }",
            "style (.a) { box {} }",
        ),
        (
            parse_top_item,
            "extern readonly secret hp: Length = \"hud.hp\" @codec(\"length-text\")",
            "extern readonly readonly hp: Length",
        ),
        (
            parse_top_item,
            "action strike() = \"phantom.strike\"",
            "action strike = \"phantom.strike\"",
        ),
        (
            parse_top_item,
            "template T { param inout! x: Int\n event select(Int)\n forward root: Props<Paint>\n out size: Int = x\n let y = x }",
            "template T { forward node: Props<Paint> }",
        ),
        (
            parse_top_item,
            "template T { param x: \"a\" | \"b\"? }",
            "template T { param x: \"a\" || \"b\" }",
        ),
        (
            parse_body_item,
            "box { root: 1; if: 2; root { width: 1px } ui::root {} style::Button(); timeline::Scrubber {} }",
            "box { root { box {} } }",
        ),
        (
            parse_body_item,
            "box { if (true) {}\nelse-mode: 1\nelse::Node {} }",
            "box { else {} }",
        ),
        (
            parse_body_item,
            "box { text(r\"a\nb\") export @part(caption) }",
            "box { text(\"a\")\nexport @part(caption) }",
        ),
        (
            parse_body_item,
            "Card(value <=>? (x ?? y), x: 1, x + 2) ...root {}",
            "Card(value = x)",
        ),
        (
            parse_body_item,
            "match (x) @key(\"m\") { A(_) | B(_) => {} -1 | -2px => {} }",
            "match (x) { A(true) => {} }",
        ),
        (
            parse_body_item,
            "for row, idx in (rows) key (row.id) @bounded(max: 3) {}",
            "for row, null in (rows) key (row.id) {}",
        ),
        (
            parse_body_item,
            "on click-event(v) => { let x: Int = v\n emit write_intent(target, x) }",
            "on click => emit save(1, 2)",
        ),
        (
            parse_body_item,
            "box { command-context { mask: 1; mask-key: 2; mask a } }",
            "box { command-context { mask } }",
        ),
        (
            parse_selector,
            "ns::Comp::part(key)[size=-1]:not(.a)",
            "ns::Comp::part(key)::part(other)",
        ),
        (parse_selector, "&ref::part(key):not", "&ref::other(key)"),
        (parse_selector, "::part(key):hover", ".a :hover"),
        (
            parse_expr,
            "match (x) { \"a\" | \"b\" => 1, T::C(_) => 2, -1 => 3 }",
            "match (x) { A || B => 1 }",
        ),
        (parse_expr, "f(named: x, x + 1)", "f(named <=> x)"),
        (parse_expr, "$(outer::inner::font.size-2xs)", "$(font[x])"),
        (
            parse_expr,
            "f\"{a ? b : c:.0} {x:.18} {x:.2 /* } */}\"",
            "f\"{x:.19}\"",
        ),
    ] {
        check("dispatch", valid, parser, true);
        check("dispatch", invalid, parser, false);
    }
}

#[test]
fn binder_and_removed_constructs() {
    for binder in ["true", "false", "null", "match"] {
        for source in [
            format!("extern {binder}: Int"),
            format!("action {binder}()"),
            format!("state {binder}: Int = 1"),
            format!("computed {binder}: Int = 1"),
            format!("import \"a\" as {binder}"),
            format!("template T {{ param {binder}: Int }}"),
            format!("template T {{ event {binder}() }}"),
            format!("template T {{ out {binder}: Int = 1 }}"),
        ] {
            check("binder", &source, parse_top_item, false);
        }
        for source in [
            format!("let {binder} = 1"),
            format!("on click({binder}) => emit save()"),
            format!("for {binder} in (xs) key (1) {{}}"),
            format!("box &{binder}"),
            format!("slot item({binder})"),
            format!("consume \"a\" as {binder}: Int"),
        ] {
            check("binder", &source, parse_body_item, false);
        }
    }
    for source in [
        "recipe T {}",
        "layer unlayered {}",
        "@forward(width, x)",
        "@a11y {}",
        "@when(true) {}",
        "@future()",
    ] {
        check("removed", source, parse_top_item, false);
    }
    for source in [
        "box ...{}",
        "box @when(true)",
        "box @forward(width, x)",
        "box { @a11y {} }",
        "box @future()",
    ] {
        check("removed", source, parse_body_item, false);
    }
}

fn assert_leaves(p: &Parse, source: &str) -> Vec<SyntaxToken> {
    let mut stack = vec![SyntaxElement::Node(p.root())];
    let mut leaves = Vec::new();
    let mut reconstructed = String::new();
    while let Some(element) = stack.pop() {
        match element {
            SyntaxElement::Node(node) => stack.extend(
                node.children_with_tokens()
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev(),
            ),
            SyntaxElement::Token(token) => {
                assert_eq!(token.range().start as usize, reconstructed.len());
                reconstructed.push_str(token.text());
                if !token.range().is_empty() {
                    leaves.push(token);
                }
            }
        }
    }
    assert_eq!(reconstructed, source);
    assert_eq!(p.lossless_print(), source);
    assert_eq!(p.root().text(), source);
    leaves
}

#[test]
fn directive_payloads() {
    use DirectiveOwner::*;
    for (owner, standalone, source) in [
        (Node, false, "@anchor(\"node\")"),
        (Node, false, "@key(\"node\")"),
        (Extern, false, "@codec(\"codec\")"),
        (Module, true, "@layer(reset)"),
        (Theme, false, "@theme(contrast: true)"),
        (Node, false, "@theme(apply: [dark, contrast])"),
        (
            Module,
            true,
            "@tokens { export font.size-2xs: Length = 2px\n override app::theme::font.size-2xs: 3px\n private: 1 }",
        ),
        (
            Module,
            true,
            "@style-facts { size: String\n variant: Variant }",
        ),
        (Node, false, "@fact(size, sm)"),
        (Node, false, "@part(trigger)"),
        (Node, false, "@part(name: kind)"),
        (Node, false, "@attach-to(&target, route: context,)"),
        (Node, false, "@anchor-to(&target)"),
        (Node, false, "@portal(to: &host)"),
        (Node, false, "@visual-from(&control, hover, open,)"),
        (Node, false, "@class(active, x)"),
        (
            Node,
            true,
            "@focus { up: &a; down: block; left: auto; unavailable: block; scope: \"remember\" }",
        ),
        (
            Keymap,
            true,
            "@shortcut(\"Ctrl+S\", save, allow-in-text-input: false, route: \"focus\")",
        ),
        (Style, true, "@transition(opacity, 120ms, \"ease-out\")"),
        (
            Node,
            false,
            "@cue(click, \"ui/ok\", param: level, haptic: \"light\")",
        ),
        (
            VirtualFor,
            false,
            "@virtual(cols: 12, overscan: 1, adapter: \"cells\", rows: 8)",
        ),
        (
            VirtualFor,
            false,
            "@virtual(capacity: 32, adapter: \"rows\", overscan: 4)",
        ),
        (
            Node,
            false,
            "@virtual(frozen-cols: 1, when: ready, adapter: \"cells\", frozen-rows: 2)",
        ),
        (For, false, "@bounded(max: 32)"),
        (Node, false, "@container(axis: inline)"),
        (Node, false, "@input-seat(hud)"),
        (Node, false, "@material(mat, params: { semantic_name: 1 })"),
        (Module, true, "@story(\"id\")"),
    ] {
        let p = parse_directive(source, owner, standalone);
        assert_leaves(&p, source);
        assert!(p.is_ok(), "{source}: {:?}", p.diagnostics());
    }
    for fields in [
        "space: local, modal: local, clip: panel",
        "clip: panel, space: local, modal: local",
        "modal: local, clip: panel, space: local",
    ] {
        let source = format!("box @portal-host({fields})");
        check("portal fields", &source, parse_body_item, true);
    }
    for fields in [
        "track: \"glow\", frames: \"pulse\", duration: 180ms, curve: \"linear\"",
        "curve: \"linear\", duration: 180ms, frames: \"pulse\", track: \"glow\"",
        "frames: \"pulse\", iterations: 2, delay: 0ms, direction: \"reverse\", fill: \"both\", phase: \"exit\", curve: \"linear\", track: \"glow\", duration: 180ms",
    ] {
        let source = format!("box @animation({fields})");
        check("animation fields", &source, parse_body_item, true);
    }
    for source in [
        "box @portal-host(space: local, clip: panel)",
        "box @portal(to: &x, to: &y)",
        "box @portal(to: &x, extra: 1)",
        "box @virtual(adapter: \"x\", frozen_rows: 1)",
        "for x @virtual(adapter: \"x\", rows: 8) {}",
        "for x @virtual(adapter: \"x\", cols: 8, rows: 2, capacity: 4) {}",
        "box @animation(track: \"a\", frames: \"b\", duration: 1s, curve: \"x\", bad: 1)",
        "box @animation(track: \"a\", frames: \"b\", duration: 1s, curve: \"x\", track: \"b\")",
        "box { @focus { up: &a; up: &b } }",
        "box @part()",
        "box @visual-from(&ref)",
    ] {
        check("invalid payload", source, parse_body_item, false);
    }
}

#[test]
fn committed_ownership_and_diagnostic_spans() {
    use SyntaxKind as K;
    let source = "box { root: 1\n root { width: 1px } ui::root {} style::Button {} if (true) {}\n else-mode: 1\n else::Node {} text(r\"multi\nline\") export @part(caption) }";
    let p = parse_body_item(source);
    assert!(p.is_ok(), "{:?}", p.diagnostics());
    assert_leaves(&p, source);
    for (text, kind) in [
        ("root: 1", K::Property),
        ("root { width: 1px }", K::RootBlock),
        ("ui::root {}", K::Node),
        ("style::Button {}", K::Node),
        ("else-mode: 1", K::Property),
        ("else::Node {}", K::Node),
        ("export @part(caption)", K::ExportPart),
    ] {
        let node = p
            .root()
            .descendants()
            .find(|n| n.kind() == kind && n.text().trim() == text)
            .unwrap_or_else(|| panic!("missing {kind:?}: {text}"));
        if kind == K::ExportPart {
            assert_eq!(node.parent().unwrap().kind(), K::Node);
        }
        if text == "else-mode: 1" {
            assert_eq!(node.parent().unwrap().kind(), K::Node);
        }
    }
    for (parser, source, offending, code) in [
        (
            parse_body_item as fn(&str) -> Parse,
            "box { text(\"x\")\n export @part(caption) }",
            "export",
            DiagnosticCode::UnexpectedToken,
        ),
        (
            parse_top_item,
            "extern readonly readonly x: Int",
            "readonly",
            DiagnosticCode::DuplicateModifier,
        ),
        (
            parse_top_item,
            "template T { choreography flow(x) { from * -> A { &node { play \"a\" duration: 1s curve: \"linear\" extra: 1 } } } }",
            "extra",
            DiagnosticCode::UnexpectedToken,
        ),
    ] {
        let p = parser(source);
        assert_leaves(&p, source);
        let start = source.rfind(offending).unwrap() as u32;
        let diagnostic = &p.diagnostics()[0];
        assert_eq!(diagnostic.code, code);
        assert_eq!(
            diagnostic.range,
            TextRange::new(start, start + offending.len() as u32)
        );
    }
}

#[test]
fn choreography_tracks() {
    for source in [
        "template T { choreography flow(x) { from * -> A { handoff: overlap(1ms)\n cue(\"ok\", param: 1, haptic: \"soft\") at 0ms\n &node { transition opacity curve: \"linear\" duration: a recover b phase: exit at 0ms } } } }",
        "template T { choreography flow(x) { from A -> B { handoff: wait-exit\n &node { play \"fade\" duration: 1ms curve: \"linear\" } } } }",
    ] {
        check("motion", source, parse_top_item, true);
    }
    for source in [
        "template T { choreography flow(x) { from A => B {} } }",
        "template T { choreography flow(x) { from A -> B { handoff: wait-exit(1ms) } } }",
        "template T { choreography flow(x) { from A -> B { handoff: overlap } } }",
        "template T { choreography flow(x) { from A -> B { handoff: unknown } } }",
        "template T { choreography flow(x) { from A -> B { handoff: wait-exit; handoff: wait-exit } } }",
        "template T { choreography flow(x) { from A -> B { &node { stop \"fade\" } } } }",
        "template T { choreography flow(x) { from A -> B { &node { play \"fade\" duration: 1ms } } } }",
        "template T { choreography flow(x) { from A -> B { &node { play \"fade\" duration: 1ms curve: \"linear\" duration: 2ms } } } }",
    ] {
        check("invalid motion", source, parse_top_item, false);
    }
}

#[test]
fn remaining_line_and_context_guards() {
    for layer in ["reset", "base", "components", "overrides"] {
        check(
            "layer",
            &format!("layer {layer} {{ style (.a) {{}} }}"),
            parse_top_item,
            true,
        );
    }
    for source in [
        "box { text(r\"a\nb\") export @part(footer = inner-footer, styles: [paint, typography,],) }",
        "box { text(r\"a\nb\") @key(\"a\"); row {} col {} grid {} spacer {} }",
        "box { width: 1 /* newline\ncomment */ height: 2 }",
        "box { if (true) {}\n else if (false) {}\n else {} }",
        "box { slot item(anchor: true, handle: target, part: trigger, row: value) {} }",
    ] {
        check("line and context", source, parse_body_item, true);
    }
    for source in [
        "box { text(r\"a\nb\") row {} }",
        "box\n{}",
        "box { width: 1 + /* newline\ncomment */ 2 }",
        "slot item(anchor: true, handle: null)",
        "slot item(relay: true, row: x)",
    ] {
        check("line and context", source, parse_body_item, false);
    }
    check(
        "nested format",
        r#"f"{f"{a ? b : c:.0}":.18}""#,
        parse_expr,
        true,
    );
    check(
        "precision comment",
        "f\"{x: /* } */ .2 /* } */}\"",
        parse_expr,
        true,
    );
    check(
        "precision expression",
        "f\"{x:{digits}}\"",
        parse_expr,
        false,
    );
    check(
        "modifier order",
        "extern secret readonly x: Int",
        parse_top_item,
        false,
    );
    check(
        "repeated inout",
        "template T { param inout inout x: Int }",
        parse_top_item,
        false,
    );
    check(
        "duplicate facts",
        "@style-facts { size: Int; size: Int }",
        parse_top_item,
        false,
    );
}
