mod support;

use fret_syntax::{
    DiagnosticCode as D, SyntaxKind as K,
    ast::{self, AstNode},
    *,
};
use support::assert_lossless;

fn assert_valid(parsed: &Parse, source: &str) {
    assert_lossless(parsed, source);
    assert!(parsed.is_ok(), "{source}: {:#?}", parsed.diagnostics());
}

#[test]
fn header_and_revision_selection() {
    for source in [
        "@fret(1)",
        "\u{feff}\t/* lead /* nested */ */\r\n@fret(1) // tail\r\n",
        "@fret(1) /*\n*/ component T() {}",
    ] {
        let parsed = parse(source);
        assert_valid(&parsed, source);
        assert_eq!(parsed.revision(), Some("1"));
        assert_eq!(parsed.root().kind(), K::Module);
        assert_eq!(
            parsed.root().children().next().unwrap().kind(),
            K::FretHeader
        );
    }
    for (source, expected) in [
        ("", D::MissingHeader),
        ("component T() {}", D::MissingHeader),
        ("@story(\"t\")", D::MissingHeader),
        ("@fret (1)", D::InvalidHeader),
        ("@ fret(1)", D::InvalidHeader),
        ("@fret( 1)", D::InvalidHeader),
        ("@fret(01)", D::InvalidHeader),
        ("@fret(-1)", D::InvalidHeader),
        ("@fret(1.0)", D::InvalidHeader),
        ("@fret(1_0)", D::InvalidHeader),
        ("@fret\n(1)", D::InvalidHeader),
        ("@fret(1) component T() {}", D::InvalidHeader),
    ] {
        let parsed = parse(source);
        assert_lossless(&parsed, source);
        assert_eq!(parsed.root().kind(), K::TokenTree);
        assert_eq!(parsed.revision(), None);
        assert_eq!(parsed.diagnostics()[0].code, expected, "{source:?}");
        assert!(
            !parsed
                .diagnostics()
                .iter()
                .any(|d| d.code == D::RepeatedHeader)
        );
    }
    let source = "@fret(1)\n@fret(1)\ncomponent Good() {}";
    let parsed = parse(source);
    assert_lossless(&parsed, source);
    assert_eq!(parsed.root().kind(), K::Module);
    assert_eq!(parsed.revision(), Some("1"));
    let [diagnostic] = parsed.diagnostics() else {
        panic!("{:?}", parsed.diagnostics())
    };
    assert_eq!(diagnostic.code, D::RepeatedHeader);
    assert_eq!(diagnostic.range, TextRange::new(9, 14));
    assert!(
        parsed
            .root()
            .children()
            .any(|node| node.kind() == K::Component)
    );
}

#[test]
fn unsupported_revisions_keep_the_tolerant_tree() {
    for revision in ["0", "2", "99999999999999999999"] {
        let source = format!(
            "\u{feff}@fret({revision})\r\nfuture [{{ data: 100sec }}, f\"{{a:.2}}\", @future(foo), $(legacy)]"
        );
        let parsed = parse(&source);
        assert_lossless(&parsed, &source);
        assert_eq!(parsed.revision(), Some(revision));
        let root = parsed.root();
        assert_eq!(root.kind(), K::TokenTree);
        assert!(root.descendants().any(|n| n.kind() == K::TokenTreeGroup));
        assert!(root.descendants().any(|n| n.kind() == K::FormatTree));
        assert_eq!(root.green(), index_token_tree(&source).root().green());
        let [d] = parsed.diagnostics() else {
            panic!("{:?}", parsed.diagnostics())
        };
        assert_eq!(d.code, D::UnsupportedGrammarRevision);
        assert_eq!(
            &source[d.range.start as usize..d.range.end as usize],
            revision
        );
    }
    for source in [
        "@fret(2)\n[({",
        "@fret(2)\nf\"{x",
        "@fret(2)\n]}",
        "@fret(2)\n@fret(2)",
    ] {
        let parsed = parse(source);
        assert!(!parsed.is_ok());
        assert_lossless(&parsed, source);
    }
}

#[test]
fn byte_entry_rejects_the_first_invalid_byte() {
    for (source, start) in [
        (&b"@fret(1)\n\xffabc"[..], 9),
        (&b"@fret(1)\n// \xf0\x9f"[..], 12),
    ] {
        let diagnostic = parse_bytes(source).unwrap_err();
        assert_eq!(diagnostic.code, D::InvalidUtf8);
        assert_eq!(diagnostic.range, TextRange::new(start, start + 1));
    }
    let source = "\u{feff}@fret(1)\n/* 🧪 */";
    assert_valid(&parse_bytes(source.as_bytes()).unwrap(), source);
}

#[test]
fn forbidden_controls_in_all_lexical_modes() {
    for (code, chars) in [
        (
            D::BidiControlCharacter,
            vec![
                '\u{061c}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}',
                '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
            ],
        ),
        (
            D::ZeroWidthControlCharacter,
            vec!['\u{200b}', '\u{200c}', '\u{200d}', '\u{2060}', '\u{feff}'],
        ),
        (
            D::ControlCharacter,
            vec![
                '\0', '\u{000b}', '\u{001f}', '\u{007f}', '\u{0085}', '\u{009f}',
            ],
        ),
        (D::BareCarriageReturn, vec!['\r']),
    ] {
        for ch in chars {
            for (prefix, suffix) in [
                ("", "x"),
                ("// ", "tail\n"),
                ("/// ", "tail\n"),
                ("/* ", " */"),
                ("const a: String = r#\"", "\"#"),
                ("const a: String = \"", "\""),
                ("const a: String = f\"", "\""),
                ("const a: String = f\"{x ", "}\""),
                ("const a: String = f\"{x:.2 /* ", " */}\""),
            ] {
                let source = format!("@fret(1)\n{prefix}{ch}{suffix}");
                let p = parse(&source);
                assert_lossless(&p, &source);
                let start = ("@fret(1)\n".len() + prefix.len()) as u32;
                assert!(
                    p.diagnostics().iter().any(|d| d.code == code
                        && d.range == TextRange::new(start, start + ch.len_utf8() as u32)),
                    "{source:?}: {:?}",
                    p.diagnostics()
                );
            }
        }
    }
    let source = r##"f"a\u{202e}\u{0}\u{feff} {r#"// /* */"#}""##;
    assert_valid(&parse_expr(source), source);
}

#[test]
fn unterminated_comments_include_the_original_nested_span() {
    let source = "@fret(1)\n/* outer /* nested */\n世界";
    let p = parse(source);
    let tokens = assert_lossless(&p, source);
    let comment = tokens
        .iter()
        .find(|token| token.kind() == K::BlockComment)
        .unwrap();
    let [diagnostic] = p.diagnostics() else {
        panic!("{:?}", p.diagnostics())
    };
    assert_eq!(diagnostic.code, D::UnterminatedComment);
    assert_eq!(diagnostic.spec_code(), Some("E105"));
    assert_eq!(diagnostic.range, comment.range());
}

#[test]
fn missing_delimiters_preserve_following_siblings() {
    for body in [
        "text(max(12dp,\n",
        "text(f\"unterminated\n",
        "text(value ? missing\n",
        "if { row {} }\n",
    ] {
        let source = format!("@fret(1)\ncomponent View() {{\n  {body}  text &kept(\"ok\")\n}}\n");
        let p = parse(&source);
        assert_lossless(&p, &source);
        assert!(!p.is_ok(), "{source}");
        assert!(
            p.root()
                .descendants()
                .filter_map(ast::Node::cast)
                .any(|node| {
                    node.reference()
                        .is_some_and(|reference| reference.name().unwrap().text() == "kept")
                }),
            "{source}: {:?}",
            p.diagnostics()
        );
    }
}

#[test]
fn missing_initializer_keeps_the_following_declaration() {
    for separator in ["\n", "\r\n", " /* line\n break */ "] {
        for (source, kind) in [
            ("const kept: Int = 1", K::ConstDecl),
            ("fn kept() -> Int = 1", K::FnDecl),
            ("component Kept() {}", K::Component),
            ("import \"kept.fret\"", K::Import),
            ("@story(\"kept\")", K::Directive),
            ("@mod override Kept {}", K::ModOverride),
        ] {
            let module = format!("@fret(1)\nconst broken: Int ={separator}{source}");
            let p = parse(&module);
            assert_lossless(&p, &module);
            assert!(
                p.diagnostics()
                    .iter()
                    .any(|d| d.code == D::MissingExpression),
                "{module}: {:?}",
                p.diagnostics()
            );
            let item = p.root().children().last().unwrap();
            assert_eq!(item.kind(), kind, "{module}");
            assert_eq!(item.text(), source);
        }
    }
    for rhs in ["const", "fn(1)", "context::current", "type + 2"] {
        let source = format!("@fret(1)\nconst value: Int =\n{rhs}\n");
        assert_valid(&parse(&source), &source);
    }
}

#[test]
fn extra_pure_block_tail_keeps_following_component_member() {
    let source =
        "@fret(1)\ncomponent Demo() {\n  out size: Int { first\nsecond }\n  event valid()\n}\n";
    let p = parse(source);
    assert_lossless(&p, source);
    assert_eq!(p.diagnostics().len(), 1);
    let component = p.root().children().find_map(ast::Component::cast).unwrap();
    let items = component
        .items()
        .map(|node| node.syntax().kind())
        .collect::<Vec<_>>();
    assert_eq!(items, [K::Out, K::Event]);
    let block = component
        .syntax()
        .descendants()
        .find_map(ast::PureBlock::cast)
        .unwrap();
    assert_eq!(block.tail().unwrap().syntax().text(), "first");
}

#[test]
fn misplaced_node_handle_recovers_the_body_and_following_node() {
    let source = "@fret(1)\ncomponent Demo() {\n Button(label: \"Save\") &wrong @focus() { text(\"Save\") }\n Button &cancel(label: \"Cancel\")\n}";
    let p = parse(source);
    assert_lossless(&p, source);
    let component = p.root().children().find_map(ast::Component::cast).unwrap();
    let nodes = component
        .items()
        .filter_map(|node| ast::Node::cast(node.syntax().clone()))
        .collect::<Vec<_>>();
    assert!(nodes[0].reference().is_none());
    assert_eq!(nodes[0].items().count(), 1);
    assert_eq!(nodes[0].directives().count(), 1);
    assert_eq!(nodes[1].reference().unwrap().syntax().text(), "&cancel");
    let [d] = p.diagnostics() else {
        panic!("{:?}", p.diagnostics())
    };
    assert_eq!(
        &source[d.range.start as usize..d.range.end as usize],
        "&wrong"
    );
}

fn check_edit(original: &Parse, start: usize, end: usize, replacement: &str) -> Parse {
    let mut expected = original.source().to_owned();
    expected.replace_range(start..end, replacement);
    let incremental = reparse_incremental(
        original,
        TextEdit {
            range: TextRange::new(start as u32, end as u32),
            replacement: replacement.to_owned(),
        },
    );
    let cold = parse(&expected);
    assert_lossless(&incremental, &expected);
    assert_eq!(
        incremental.revision(),
        cold.revision(),
        "{start}, {replacement:?}"
    );
    assert_eq!(
        incremental.root().green(),
        cold.root().green(),
        "{start}, {replacement:?}: {expected}"
    );
    assert_eq!(
        incremental.diagnostics(),
        cold.diagnostics(),
        "{start}, {replacement:?}: {expected}"
    );
    assert_eq!(
        incremental.checkpoints(),
        cold.checkpoints(),
        "{start}, {replacement:?}: {expected}"
    );
    incremental
}

#[test]
fn incremental_sweeps_match_cold_trees_diagnostics_and_checkpoints() {
    let source = r##"@fret(1) // 😀
const eye: Color = #f0a
skin Accent { pad: 20dp; color: $env.color }
component View(data: List<Int>=[]) {
    row &root
    @focus(remember: true) {
        text(f"你好 {a ? b : c:.2}")
        text(r#"raw
{a}"#)
    }
}
@story("view")
"##;
    let original = parse(source);
    assert_valid(&original, source);
    for (start, ch) in source.char_indices() {
        for (end, replacement) in [
            (start, "x"),
            (start + ch.len_utf8(), ""),
            (start + ch.len_utf8(), "}"),
        ] {
            check_edit(&original, start, end, replacement);
        }
    }
}

#[test]
fn incremental_revision_and_contextual_tokens() {
    let source = "\u{feff}@fret(1)\r\n// 😀\ncomponent C(rows: List<List<Int>>=[]) {\n  text(f\"{deep.0.10:.2 /* } */}\") as export part label: Skin<Paint>\n}\n";
    let original = parse(source);
    assert_valid(&original, source);
    for (old, new) in [
        ("1)", "2)"),
        ("1)", "99999999999999999999)"),
        ("1)", "01)"),
        ("0.10", "0.01"),
        ("List<Int>>=", "List<Int>> ="),
        (".2", ".19"),
        ("as export", "\nas export"),
        ("😀", "世界"),
        ("/* } */", "/* } \n */"),
    ] {
        let start = source.find(old).unwrap();
        check_edit(&original, start, start + old.len(), new);
    }
}

fn property(parsed: &Parse, name: &str) -> SyntaxNode {
    parsed
        .root()
        .descendants()
        .find(|node| node.kind() == K::Property && node.text().starts_with(name))
        .unwrap()
}

#[test]
fn incremental_reuses_unchanged_nested_properties() {
    let source = "@fret(1)\nskin Box {\nwidth: 20px\nheight: 30px\n}\n";
    let before = parse(source);
    assert_valid(&before, source);
    let start = source.find("20px").unwrap();
    let after = check_edit(&before, start, start + 2, "400");
    assert!(after.is_ok());
    let old_height = property(&before, "height");
    let new_height = property(&after, "height");
    assert!(std::sync::Arc::ptr_eq(
        old_height.green(),
        new_height.green()
    ));
    assert_eq!(new_height.range().start, old_height.range().start + 1);
}

#[test]
fn repeated_delimited_edits_reuse_unchanged_siblings() {
    let source = "@fret(1)\nskin Box {\nwidth: (1)\nheight: 30px\n}\n";
    let mut parsed = parse(source);
    assert_valid(&parsed, source);
    let start = source.find("width: (").unwrap() + "width: (".len();
    let height = property(&parsed, "height");
    for (iteration, replacement) in ["2", "1"].into_iter().cycle().take(150).enumerate() {
        parsed = check_edit(&parsed, start, start + 1, replacement);
        assert!(parsed.is_ok());
        assert!(
            std::sync::Arc::ptr_eq(height.green(), property(&parsed, "height").green()),
            "height lost green-node reuse on edit {}",
            iteration + 1
        );
    }
}

#[test]
fn incremental_pure_block_switch_respects_sibling_boundaries() {
    for (separator, valid) in [
        (" ", false),
        ("; ", true),
        ("\n", true),
        (" /* line\n break */ ", true),
    ] {
        let source =
            format!("@fret(1)\nfn value() -> Int {{ x: 1 }}{separator}const next: Int = 1");
        // The original expression is a record enclosed in a PureBlock.
        let source = source.replace("{ x: 1 }", "{ { x: 1 } }");
        let before = parse(&source);
        assert_valid(&before, &source);
        let start = source.find("{ {").unwrap();
        let end = start + "{ { x: 1 } }".len();
        let after = check_edit(&before, start, end, "= { x: 1 }");
        assert_eq!(
            after.is_ok(),
            valid,
            "{}: {:?}",
            after.source(),
            after.diagnostics()
        );
    }
}

#[test]
fn doc_comments_attach_only_across_contiguous_doc_lines() {
    let source = concat!(
        "@fret(1) /// header tail\n",
        "/// detached\n\n",
        "/// choose a value\n",
        "\t/// with a label\n",
        "export(package) struct Choice<T> {\n",
        "    /// shown to the user\n",
        "    label: String /// trailing\n",
        "    /* comment\n    /// inside block */\n",
        "    value: T\n",
        "}\n",
        "enum View {\n",
        "    /// first variant\n",
        "    One, /// comma tail\n",
        "    Two,\n",
        "}\n",
        "component Main(\n",
        "    /// ignored by the comment below\n",
        "    // ordinary\n",
        "    label: String,\n",
        ") {\n",
        "    if open {}\n",
        "    /// available after the preceding branch\n",
        "    slot rows\n",
        "    Card() {\n",
        "        /// exported label\n",
        "        export part label = inner\n",
        "    }\n",
        "}\n",
    );
    fn docs<T: AstNode>(node: T) -> Vec<String> {
        node.doc_comments()
            .into_iter()
            .map(|doc| doc.text().to_owned())
            .collect()
    }
    for source in [source.to_owned(), source.replace('\n', "\r\n")] {
        let p = parse(&source);
        assert_valid(&p, &source);
        let root = p.root();
        let record = ast::child::<ast::Struct>(&root).unwrap();
        assert_eq!(
            docs(record.clone()),
            ["/// choose a value", "/// with a label"]
        );
        let mut fields = record.fields();
        assert_eq!(docs(fields.next().unwrap()), ["/// shown to the user"]);
        assert!(docs(fields.next().unwrap()).is_empty());
        let enum_ = ast::child::<ast::Enum>(&root).unwrap();
        let mut cases = enum_.cases();
        assert_eq!(docs(cases.next().unwrap()), ["/// first variant"]);
        assert!(docs(cases.next().unwrap()).is_empty());
        assert!(docs(root.descendants().find_map(ast::Param::cast).unwrap()).is_empty());
        assert_eq!(
            docs(root.descendants().find_map(ast::Slot::cast).unwrap()),
            ["/// available after the preceding branch"]
        );
        assert_eq!(
            docs(root.descendants().find_map(ast::ExportPart::cast).unwrap()),
            ["/// exported label"]
        );
    }
}

#[test]
fn utf16_and_byte_coordinates() {
    let p = parse("@fret(1)\r\n// 中😀\n");
    let index = p.line_index();
    let cr = p.source().find('\r').unwrap() as u32;
    let line_end = Position {
        line: 0,
        column: cr,
    };
    assert_eq!(index.utf16_position(cr), Some(line_end));
    assert_eq!(index.utf16_position(cr + 1), Some(line_end));
    assert_eq!(index.utf16_offset(line_end), Some(cr));
    assert_eq!(
        index.utf16_position(cr + 2),
        Some(Position { line: 1, column: 0 })
    );
    let offset = p.source().find('😀').unwrap() as u32;
    assert_eq!(
        index.utf16_position(offset),
        Some(Position { line: 1, column: 4 })
    );
    assert_eq!(
        index.utf16_offset(Position { line: 1, column: 6 }),
        Some(offset + 4)
    );
    assert_eq!(index.utf16_offset(Position { line: 1, column: 5 }), None);
    assert_eq!(
        index.byte_position(offset),
        Some(Position { line: 1, column: 6 })
    );
    assert_eq!(
        index.byte_offset(Position { line: 1, column: 6 }),
        Some(offset)
    );
}

#[test]
fn invalid_edit_diagnostics_anchor_to_valid_boundaries() {
    let source = "@fret(1)\n// 😀";
    let before = parse(source);
    let emoji = source.find('😀').unwrap() as u32;
    for range in [
        TextRange::new(u32::MAX, u32::MAX),
        TextRange::new(4, 3),
        TextRange::new(emoji + 1, emoji + 2),
    ] {
        let after = reparse_incremental(
            &before,
            TextEdit {
                range,
                replacement: String::new(),
            },
        );
        let diagnostic = &after.diagnostics()[0];
        assert_eq!(diagnostic.code, DiagnosticCode::InvalidEdit);
        assert!(
            source
                .get(diagnostic.range.start as usize..diagnostic.range.end as usize)
                .is_some()
        );
        assert!(
            diagnostic
                .message
                .contains(&format!("{}..{}", range.start, range.end))
        );
        assert_lossless(&after, source);
    }
}

#[test]
fn byte_budget_rejects_inputs_and_edits_without_a_new_snapshot() {
    let limits = ParseLimits {
        max_bytes: 32,
        ..ParseLimits::default()
    };
    let rejected = parse_with_limits(&"x".repeat(33), limits);
    assert_eq!(
        rejected.diagnostics()[0].code,
        DiagnosticCode::ByteLimitExceeded
    );
    assert_lossless(&rejected, "");

    let source = "@fret(1)\ncomponent Good() {}";
    let before = parse_with_limits(source, limits);
    let after = reparse_incremental(
        &before,
        TextEdit {
            range: TextRange::new(0, 0),
            replacement: "x".repeat(33),
        },
    );
    assert_eq!(
        after.diagnostics()[0].code,
        DiagnosticCode::ByteLimitExceeded
    );
    assert_lossless(&after, source);
    assert!(std::sync::Arc::ptr_eq(
        before.root().green(),
        after.root().green()
    ));
    assert_eq!(before.source().as_ptr(), after.source().as_ptr());
}

#[test]
fn lexical_error_budget_preserves_healthy_prefix() {
    let prefix = "@fret(1)\ncomponent Good() {}\n";
    let tail = "😀 \n".repeat(64);
    let source = format!("{prefix}{tail}");
    let parsed = parse_with_limits(
        &source,
        ParseLimits {
            max_errors: 2,
            ..ParseLimits::default()
        },
    );
    assert_lossless(&parsed, &source);
    let children: Vec<_> = parsed.root().children().collect();
    assert_eq!(
        children
            .iter()
            .filter(|node| node.kind() == SyntaxKind::ErrorNode)
            .count(),
        1
    );
    assert!(
        children.iter().any(
            |node| node.kind() == SyntaxKind::Component && node.text() == "component Good() {}"
        )
    );
    assert_eq!(children.last().unwrap().text(), tail);

    let source =
        "@fret(1)\ncomponent Good() {}\ncomponent Broken() { hi ??? unread }\ncomponent Tail() {}";
    let parsed = parse_with_limits(
        source,
        ParseLimits {
            max_errors: 1,
            ..ParseLimits::default()
        },
    );
    assert_lossless(&parsed, source);
    let root = parsed.root();
    let tail = root.children().last().unwrap();
    assert_eq!(tail.kind(), SyntaxKind::ErrorNode);
    assert_eq!(tail.text(), " ??? unread }\ncomponent Tail() {}");
}

#[test]
fn dense_sources_bound_lexer_storage_and_incremental_edits_match_cold() {
    let limits = ParseLimits::default();
    let prefix = "@fret(1)\nskin Good { width: a; }\n";
    let restart_budget = 1 << 19;
    let prefix_tokens = lexer::lex(prefix, limits).tokens.len() - 1;
    let source = format!("{prefix}{}", "\n".repeat(restart_budget - prefix_tokens));
    let before = parse_with_limits(&source, limits);
    assert!(before.is_ok(), "{:?}", before.diagnostics());
    let start = (prefix.find("a;").unwrap()) as u32;
    let edit = TextEdit {
        range: TextRange::new(start, start + 1),
        replacement: "a + b".into(),
    };
    let after = reparse_incremental(&before, edit);
    let cold = parse_with_limits(after.source(), limits);
    assert_eq!(after.diagnostics(), cold.diagnostics());
    assert_eq!(after.checkpoints(), cold.checkpoints());
    assert_eq!(after.root().green(), cold.root().green());
    assert_eq!(
        cold.diagnostics()[0].code,
        DiagnosticCode::TokenLimitExceeded
    );
    assert_eq!(
        cold.root().children().last().unwrap().kind(),
        SyntaxKind::ErrorNode
    );

    let token_budget = 1 << 20;
    let source = format!("f\"{}\"", "{{".repeat(token_budget));
    let lexed = lexer::lex(&source, limits);
    assert_eq!(
        lexed.diagnostics[0].code,
        DiagnosticCode::TokenLimitExceeded
    );
    assert_eq!(lexed.truncation, Some((2 * token_budget) as u32));
    assert_eq!(lexed.tokens.len(), token_budget + 2);

    let limits = ParseLimits {
        max_depth: 12,
        ..limits
    };
    let source = format!("{prefix}{}", "(".repeat(4096));
    let lexed = lexer::lex(&source, limits);
    assert_eq!(
        lexed.diagnostics[0].code,
        DiagnosticCode::DepthLimitExceeded
    );
    assert_eq!(
        lexed.truncation,
        Some((prefix.len() + limits.max_depth) as u32)
    );
    let parsed = parse_with_limits(&source, limits);
    assert_lossless(&parsed, &source);
    assert_eq!(
        parsed.root().children().last().unwrap().text(),
        "(".repeat(4096 - limits.max_depth)
    );
}

#[test]
fn depth_and_error_budgets_leave_a_lossless_tree() {
    let cases = [
        format!(
            "@fret(1)\ntype Nested = {}Int{}",
            "List<".repeat(2000),
            ">".repeat(2000)
        ),
        format!(
            "@fret(1)\ncomponent C() {{ {}row{}\n}}",
            "row { ".repeat(2000),
            " }".repeat(2000)
        ),
        format!(
            "@fret(1)\nconst broken: Int = {}1{}",
            "(".repeat(2000),
            ")".repeat(2000)
        ),
        format!("@fret(1)\nconst broken: Int = 1{}", " + 1".repeat(2000)),
        format!("@fret(1)\nconst broken: Int = x{}", " ?? x".repeat(2000)),
        format!(
            "@fret(1)\nconst bad: String = {}x{}",
            "f\"{".repeat(2000),
            "}\"".repeat(2000)
        ),
        format!("@fret(1)\n{}x{}", "/*".repeat(2000), "*/".repeat(2000)),
        "@fret(1)\ncomponent C() { on x => { emit reset({??? 𐐷\0\r\u{202e}".into(),
    ];
    for (max_depth, max_errors) in [(0, 1), (8, 2), (32, 4), (128, 128), (usize::MAX, 8)] {
        let limits = ParseLimits {
            max_depth,
            max_errors,
            ..ParseLimits::default()
        };
        for source in &cases {
            let p = parse_with_limits(source, limits);
            assert!(!p.is_ok());
            assert!(p.diagnostics().len() <= max_errors);
            assert_lossless(&p, source);
        }
    }
}

#[test]
fn malformed_syntax_mutations_are_bounded_and_lossless() {
    let symbols = [
        "a", "\r", "\n", "😀", "中", "\"", "\\", "{", "}", "[", "]", "(", ")", "?", ":", "-", "@",
        "/", "*", "#", "f\"", "r#\"", "$", "...", "1_0px", "&", "\u{202e}", "?.", "<=>?", ">>=",
    ];
    let mut seed = 71u64;
    let prefix = "@fret(1)\ncomponent Foo() {\n";
    for _ in 0..1500 {
        let mut source = prefix.to_owned();
        for _ in 0..64 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            source.push_str(symbols[(seed >> 32) as usize % symbols.len()]);
        }
        let limits = ParseLimits {
            max_depth: 24,
            max_errors: 8,
            ..ParseLimits::default()
        };
        let parsed = parse_with_limits(&source, limits);
        assert_lossless(&parsed, &source);
        assert!(parsed.diagnostics().len() <= limits.max_errors);
        for parser in [
            parse_expr as fn(&str) -> Parse,
            parse_selector,
            parse_body_item,
            parse_top_item,
            parse_type,
            parse_interpolation,
            parse_token_path,
            index_token_tree,
            parse_directive_payload,
        ] {
            let fragment = &source[prefix.len()..];
            assert_lossless(&parser(fragment), fragment);
        }
    }
}

#[test]
fn truncated_sources_round_trip_at_every_character_boundary() {
    let source = "@fret(1)\ncomponent C(x: Secret<List<String>>=null) {\n text(f\"{data?.name ?? r#\"你\"#} {value:.4}\")\n}\n";
    assert_valid(&parse(source), source);
    for (end, _) in source.char_indices() {
        let prefix = &source[..end];
        let parsed = parse(prefix);
        assert_lossless(&parsed, prefix);
    }
}

#[test]
fn unmatched_token_tree_closers_progress_with_a_zero_depth_budget() {
    let limits = ParseLimits {
        max_depth: 0,
        max_errors: usize::MAX,
        ..ParseLimits::default()
    };
    let source = ")]}";
    let parsed = index_token_tree_with_limits(source, limits);
    assert_lossless(&parsed, source);
    assert_eq!(
        parsed
            .diagnostics()
            .iter()
            .filter(|d| d.code == D::UnexpectedToken)
            .count(),
        3
    );
}

#[test]
fn missing_generic_closers_preserve_outer_items() {
    for next in ["state ready: Bool = true", "state ready: Bool = a > b"] {
        for prefix in ["List<\n", "List<\n Map<Number>,\n"] {
            let source = format!("@fret(1)\nextern size: {prefix}{next}");
            let p = parse(&source);
            assert_lossless(&p, &source);
            let [diagnostic] = p.diagnostics() else {
                panic!("{:?}", p.diagnostics())
            };
            assert!(diagnostic.inferred);
            let sibling = p.root().children().last().unwrap();
            assert_eq!(sibling.kind(), K::State);
            assert_eq!(sibling.text(), next);
        }
    }
    let source =
        "@fret(1)\nextern size: List<\n Map<Number>,\n state,\n>\nstate ready: Bool = true";
    let p = parse(source);
    assert_valid(&p, source);
}
