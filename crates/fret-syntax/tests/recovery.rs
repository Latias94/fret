use fret_syntax::*;

#[test]
fn misplaced_module_declarations_keep_the_following_template_items() {
    for (keyword, item) in [
        ("import", "import \"other.fret\" as other"),
        ("theme", "theme night {\n    @theme(palette: \"dark\")\n}"),
        ("extern", "extern count: Int"),
        ("action", "action save()"),
        ("export", "export template Private {}"),
    ] {
        let source = format!("@fret(1)\ntemplate Main {{\n{item}\nbox &kept {{}}\n}}\n");
        let parsed = parse(&source);
        assert_lossless(&parsed, &source);
        let [diagnostic] = parsed.diagnostics() else {
            panic!("{item}: {:?}", parsed.diagnostics());
        };
        assert_eq!(
            diagnostic.message,
            format!("top-level declaration '{keyword}' cannot appear inside a template body"),
        );
        assert!(
            parsed
                .root()
                .descendants()
                .any(|node| { node.kind() == SyntaxKind::Node && node.text() == "box &kept {}" })
        );
    }
}

#[test]
fn module_and_style_let_keep_lexical_cst_boundaries() {
    let source = "@fret(1)\nlet radius_base: Number = 4\nstyle (.button) {\nlet round = radius_base * 2; radius: round\n:hover { let round = radius_base; radius: round }\n}\n";
    let parsed = parse(source);
    assert_lossless(&parsed, source);
    assert!(parsed.is_ok(), "{:?}", parsed.diagnostics());
    assert_eq!(
        parsed
            .root()
            .descendants()
            .filter(|node| node.kind() == SyntaxKind::Let)
            .count(),
        3,
    );
}

fn assert_lossless(p: &Parse, src: &str) {
    assert_eq!(p.root().text(), src);
    assert_eq!(p.lossless_print(), src);
    let mut reconstructed = String::new();
    let mut stack = vec![SyntaxElement::Node(p.root())];
    while let Some(element) = stack.pop() {
        match element {
            SyntaxElement::Node(node) => {
                let children: Vec<_> = node.children_with_tokens().collect();
                stack.extend(children.into_iter().rev());
            }
            SyntaxElement::Token(token) => {
                assert_eq!(token.range().start as usize, reconstructed.len());
                reconstructed.push_str(token.text());
            }
        }
    }
    assert_eq!(reconstructed, src);
}
#[test]
fn missing_delimiters_preserve_siblings() {
    for (body, expected) in [
        ("width: a ? b\nheight: c", "height: c"),
        (
            "width: (max(12px,\nheight: 24px\ntext &label(\"Healthy\")",
            "height: 24px",
        ),
        ("if { box {} }\nheight: c", "height: c"),
        ("width: f\"oops\nheight: c", "height: c"),
    ] {
        let source = format!("@fret(1)\ntemplate Example {{\nbox {{\n{body}\n}}\n}}");
        let p = parse(&source);
        assert!(!p.is_ok());
        assert_lossless(&p, &source);
        assert!(
            p.root()
                .descendants()
                .any(|n| n.kind() == SyntaxKind::Property && n.text().trim() == expected),
            "{body}: {:?}",
            p.diagnostics()
        );
        if body.contains("Healthy") {
            assert!(p.root().descendants().any(|n| n.kind() == SyntaxKind::Node
                && n.text().contains("&label")
                && n.text().starts_with("text")));
        }
    }
    let source = "@fret(1)\ntemplate Example { @future($(app::space.md), { a: 1 }) { box {} }\ntext &label(\"Healthy\") }";
    let p = parse(source);
    assert!(p.is_ok(), "{:?}", p.diagnostics());
    assert_lossless(&p, source);
    assert!(
        p.root()
            .descendants()
            .any(|n| n.kind() == SyntaxKind::Node && n.text().starts_with("text &label"))
    );
}

#[test]
fn trailing_node_handle_reports_placement_and_preserves_the_node_body() {
    use ast::{AstNode, Node, Template};

    for misplaced in ["&save_button", "&"] {
        let source = format!(
            "@fret(1)\ntemplate Main {{\n    Button(label: \"Save\") {misplaced} @key(\"save\") {{ text(\"Save\") }}\n    Button &cancel_button(label: \"Cancel\")\n}}\n"
        );
        let parsed = parse(&source);
        assert_lossless(&parsed, &source);
        let [diagnostic] = parsed.diagnostics() else {
            panic!("{:?}", parsed.diagnostics());
        };
        assert_eq!(diagnostic.code, DiagnosticCode::UnexpectedToken);
        assert_eq!(
            diagnostic.message,
            "node handle `&name` must appear before `(...)`, e.g. `Tag &name(...)`"
        );
        let start = source.find(misplaced).unwrap() as u32;
        let range = TextRange::new(start, start + misplaced.len() as u32);
        assert_eq!(diagnostic.range, range);
        let template = parsed
            .root()
            .descendants()
            .find_map(Template::cast)
            .unwrap();
        let nodes: Vec<_> = template
            .items()
            .filter_map(|item| Node::cast(item.syntax().clone()))
            .collect();
        assert_eq!(nodes.len(), 2);
        assert!(nodes[0].reference().is_none());
        assert!(
            nodes[0]
                .syntax()
                .children()
                .any(|node| node.kind() == SyntaxKind::ErrorNode && node.range() == range)
        );
        assert_eq!(nodes[0].directives().count(), 1);
        assert!(nodes[0].items().any(|item| {
            item.syntax().kind() == SyntaxKind::Node && item.syntax().text() == r#"text("Save")"#
        }));
        assert_eq!(
            nodes[1].reference().unwrap().syntax().text(),
            "&cancel_button"
        );
    }
}

#[test]
fn incremental_sweeps_match_cold() {
    let source = "@fret(1)\r\n// title 😀\r\ntemplate Demo {\nbox &root {\n width: 2px\n /* outer /* inner */ comment */\n text(f\"你好 {a ? b : c:.2}\")\n text(r##\"raw\n{a}\"##)\n}\n}\nexport template Other { box {} }\n";
    let original = parse(source);
    assert!(original.is_ok(), "{:?}", original.diagnostics());
    for (i, ch) in source.char_indices() {
        for (end, replacement) in [(i, "x"), (i + ch.len_utf8(), ""), (i + ch.len_utf8(), "}")] {
            let edit = TextEdit {
                range: TextRange::new(i as u32, end as u32),
                replacement: replacement.into(),
            };
            let mut expected = source.to_owned();
            expected.replace_range(i..end, replacement);
            let incremental = reparse_incremental(&original, edit);
            let cold = parse(&expected);
            assert_lossless(&incremental, &expected);
            assert_eq!(
                incremental.root().green(),
                cold.root().green(),
                "{i} {replacement:?}: {expected}"
            );
            assert_eq!(
                incremental.diagnostics(),
                cold.diagnostics(),
                "{i} {replacement:?}"
            );
            assert_eq!(
                incremental.checkpoints(),
                cold.checkpoints(),
                "{i} {replacement:?}"
            );
        }
    }
}

#[test]
fn missing_initializer_keeps_the_following_node() {
    use ast::{AstNode, Node};

    for boundary in ["\n", "\r\n", " /* line\n break */ "] {
        let source = format!(
            "@fret(1)\ntemplate Card {{\n    state count: Int = 10{boundary}    box {{ opacity: count }}\n}}\n"
        );
        let original = parse(&source);
        assert!(original.is_ok(), "{:?}", original.diagnostics());
        let offset = source.find("10").unwrap() as u32;
        let incremental = reparse_incremental(
            &original,
            TextEdit {
                range: TextRange::new(offset, offset + 2),
                replacement: String::new(),
            },
        );
        let cold = parse(incremental.source());
        assert_lossless(&incremental, &source.replacen("10", "", 1));
        assert_eq!(incremental.root().green(), cold.root().green());
        assert_eq!(incremental.diagnostics(), cold.diagnostics());
        assert_eq!(incremental.diagnostics().len(), 1);
        let node = incremental
            .root()
            .descendants()
            .find_map(Node::cast)
            .unwrap();
        assert_eq!(node.syntax().text(), "box { opacity: count }");
    }
}

#[test]
fn missing_rhs_keeps_the_following_declaration() {
    use SyntaxKind as K;

    for boundary in ["\n", "\r\n", " /* line\n break */ "] {
        for (declaration, kind) in [
            ("const kept: Int = 2", K::ConstDecl),
            ("fn kept() -> Int = 2", K::FnDecl),
            ("type Kept = Int", K::TypeAlias),
            ("context kept: Int", K::ContextDecl),
            ("template Kept {}", K::Template),
            ("struct Kept {}", K::Struct),
            ("enum Kept { One }", K::Enum),
            ("import \"kept.fret\"", K::Import),
            ("export(package) const kept: Int = 2", K::ConstDecl),
            ("extern kept: Int", K::Extern),
            ("action kept()", K::Action),
            ("state kept: Int = 2", K::State),
            ("computed kept: Int = 2", K::Computed),
            ("theme kept {}", K::Theme),
            ("style (.kept) {}", K::SharedStyle),
            ("layer base {}", K::LayerBlock),
            ("keyframes kept {}", K::Keyframes),
            ("keymap Kept {}", K::Keymap),
        ] {
            let source = format!("@fret(1)\nconst broken: Int ={boundary}{declaration}");
            let parsed = parse(&source);
            assert_lossless(&parsed, &source);
            let [diagnostic] = parsed.diagnostics() else {
                panic!("{source}: {:?}", parsed.diagnostics());
            };
            assert_eq!(
                diagnostic.code,
                DiagnosticCode::MissingExpression,
                "{source}"
            );
            let kept = parsed.root().children().last().unwrap();
            assert_eq!(kept.kind(), kind, "{source}");
            assert_eq!(kept.text(), declaration);
        }
    }

    for rhs in ["const", "fn(1)", "context::current", "type + 2"] {
        let parsed = parse(&format!("@fret(1)\nconst value: Int =\n{rhs}\n"));
        assert!(parsed.is_ok(), "{rhs}: {:?}", parsed.diagnostics());
    }
}

#[test]
fn pure_block_extra_tail_keeps_the_following_template_member() {
    use ast::{AstNode, Out, Param, Template};

    for extra in ["\nsecond", "; match (value) { A => 1, _ => 2 }"] {
        let source = format!(
            "@fret(1)\ntemplate Main {{\n  out size: Int {{ first{extra} }}\n  param ok: Int\n}}\n"
        );
        let parsed = parse(&source);
        assert_lossless(&parsed, &source);
        assert_eq!(
            parsed.diagnostics().len(),
            1,
            "{source}: {:?}",
            parsed.diagnostics()
        );
        let template = parsed.root().children().find_map(Template::cast).unwrap();
        let mut items = template.items();
        let out = Out::cast(items.next().unwrap().syntax().clone()).unwrap();
        let block = out.pure_block().unwrap();
        assert_eq!(block.tail().unwrap().syntax().text(), "first");
        assert!(ast::token(block.syntax(), SyntaxKind::RBrace).is_some());
        let kept = Param::cast(items.next().unwrap().syntax().clone()).unwrap();
        assert_eq!(kept.syntax().text().trim(), "param ok: Int");
        assert!(items.next().is_none());
    }
}

#[test]
fn incremental_pure_block_switch_before_a_same_line_sibling_matches_cold() {
    check_incremental_pure_block_switch(" ", false);
    check_incremental_pure_block_switch("; ", true);
}

#[test]
fn incremental_pure_block_switch_before_a_next_line_sibling_matches_cold() {
    check_incremental_pure_block_switch("\n", true);
    check_incremental_pure_block_switch(" /* line\n break */ ", true);
}

fn check_incremental_pure_block_switch(separator: &str, expression_valid: bool) {
    for (head, sibling, end) in [
        ("fn f() -> T", "const y: Int = 1", ""),
        ("computed x: T", "const y: Int = 1", ""),
        ("template Main {\n  computed x: T", "param y: Int", "\n}"),
        ("template Main {\n  out x: T", "param y: Int", "\n}"),
    ] {
        let block = format!("@fret(1)\n{head} {{ x }}{separator}{sibling}{end}");
        let offset = block.find("{ x }").unwrap() as u32;
        let before = parse(&block);
        assert!(before.is_ok(), "{block}: {:?}", before.diagnostics());
        let expr = block.replacen("{ x }", "= { x }", 1);
        let after = reparse_incremental(
            &before,
            TextEdit {
                range: TextRange::new(offset, offset),
                replacement: "= ".into(),
            },
        );
        assert_eq!(
            after.is_ok(),
            expression_valid,
            "{expr}: {:?}",
            after.diagnostics()
        );
        let before = reparse_incremental(
            &after,
            TextEdit {
                range: TextRange::new(offset, offset + 2),
                replacement: String::new(),
            },
        );
        for (edited, expected) in [(after, expr.as_str()), (before, block.as_str())] {
            let cold = parse(expected);
            assert_lossless(&edited, expected);
            assert_eq!(edited.diagnostics(), cold.diagnostics(), "{expected}");
            assert_eq!(edited.root().green(), cold.root().green(), "{expected}");
            assert_eq!(edited.checkpoints(), cold.checkpoints(), "{expected}");
        }
    }
}

#[test]
fn pre_freeze_incremental_edits_preserve_tree_diagnostics_and_checkpoints() {
    let source = include_str!("fixtures/pre_freeze.fret").replace("\r\n", "\n");
    let mut before = parse(&source);
    assert!(before.is_ok(), "{:?}", before.diagnostics());
    for (old, new, valid) in [
        ("1_024", "1_0.2_5e-1_0", true),
        ("1_0.2_5e-1_0", "1_0.2_5e-_0", false),
        ("1_0.2_5e-_0", "1_024", true),
        ("Picker::<T>", "Picker::<T>::<T>", false),
        ("Picker::<T>::<T>", "Picker::<\r\nT,>", true),
        ("(Idle, Owner)", "(Idle)", false),
        ("(Idle)", "(Idle, Owner)", true),
        ("...root", "Card()\n     ...root", false),
        ("Card()\n     ...root", "...root", true),
        (
            "/* keep this\n    explanation */",
            "/* moved\r\n    explanation */",
            true,
        ),
        ("export(package)", "export(", false),
    ] {
        let start = before.source().find(old).unwrap();
        let end = start + old.len();
        let mut expected = before.source().to_owned();
        expected.replace_range(start..end, new);
        let after = reparse_incremental(
            &before,
            TextEdit {
                range: TextRange::new(start as u32, end as u32),
                replacement: new.into(),
            },
        );
        let cold = parse(&expected);
        assert_lossless(&after, &expected);
        assert_eq!(after.is_ok(), valid, "{new:?}: {:?}", after.diagnostics());
        assert_eq!(after.root().green(), cold.root().green(), "{new:?}");
        assert_eq!(after.diagnostics(), cold.diagnostics(), "{new:?}");
        assert_eq!(after.checkpoints(), cold.checkpoints(), "{new:?}");
        before = after;
    }
}

#[test]
fn doc_comments_attach_only_across_contiguous_doc_lines() {
    use ast::{AstNode, EnumCase, ExportPart, Field, Param, Slot, Struct};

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
        "template Main {\n",
        "    /// separated by an ordinary comment\n",
        "    // ordinary\n",
        "    param label: String\n",
        "    if (open) {}\n",
        "    /// available after the preceding branch\n",
        "    slot body\n",
        "    Card() {\n",
        "        /// exported label\n",
        "        export @part(label)\n",
        "    }\n",
        "}\n",
    );
    for source in [source.to_owned(), source.replace('\n', "\r\n")] {
        let parsed = parse(&source);
        assert_lossless(&parsed, &source);
        assert!(parsed.is_ok(), "{:?}", parsed.diagnostics());
        let root = parsed.root();
        fn docs<T: AstNode>(node: T) -> Vec<String> {
            node.doc_comments()
                .into_iter()
                .map(|doc| doc.text().to_owned())
                .collect()
        }
        let record = root.descendants().find_map(Struct::cast).unwrap();
        assert_eq!(
            docs(record.clone()),
            ["/// choose a value", "/// with a label"]
        );
        let mut fields = root.descendants().filter_map(Field::cast);
        assert_eq!(docs(fields.next().unwrap()), ["/// shown to the user"]);
        assert!(docs(fields.next().unwrap()).is_empty());
        let mut cases = root.descendants().filter_map(EnumCase::cast);
        assert_eq!(docs(cases.next().unwrap()), ["/// first variant"]);
        assert!(docs(cases.next().unwrap()).is_empty());
        assert!(docs(root.descendants().find_map(Param::cast).unwrap()).is_empty());
        assert_eq!(
            docs(root.descendants().find_map(Slot::cast).unwrap()),
            ["/// available after the preceding branch"]
        );
        assert_eq!(
            docs(root.descendants().find_map(ExportPart::cast).unwrap()),
            ["/// exported label"]
        );
    }
}
#[test]
fn limits_and_truncated_sources() {
    let limits = ParseLimits {
        max_bytes: 512,
        max_depth: 12,
        max_errors: 4,
    };
    for src in [
        "@fret(1)\n".to_owned() + &"<".repeat(400),
        format!(
            "@fret(1)\ntemplate Foo {{ width: {}x{} }}",
            "(".repeat(100),
            ")".repeat(100)
        ),
        "@fret(1)\n/* 未完 😀".into(),
        "@fret(1)\ntemplate Foo { width: f\"{a ?".into(),
        "@fret(1)\n\r😀".into(),
    ] {
        let p = parse_with_limits(&src, limits);
        assert!(!p.is_ok());
        assert!(p.diagnostics().len() <= limits.max_errors);
        assert_lossless(&p, &src);
    }
    let deep = format!("{}x{}", "(".repeat(2000), ")".repeat(2000));
    let p = parse_expr(&deep);
    assert!(!p.is_ok());
    assert_lossless(&p, &deep);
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

    let source = "@fret(1)\ntemplate Good {}";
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
    let prefix = "@fret(1)\ntemplate Good {}\n";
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
        children
            .iter()
            .any(|node| node.kind() == SyntaxKind::Template && node.text() == "template Good {}")
    );
    assert_eq!(children.last().unwrap().text(), tail);

    let source = "@fret(1)\ntemplate Good {}\ntemplate Broken { hi ??? unread }\ntemplate Tail {}";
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
    assert_eq!(tail.text(), " ??? unread }\ntemplate Tail {}");
}

#[test]
fn missing_generic_and_opaque_closers_preserve_outer_items() {
    for (source, kind, text) in [
        (
            "@fret(1)\nextern size: List<\nstate ready: Bool = true",
            SyntaxKind::State,
            "state ready: Bool = true",
        ),
        (
            "@fret(1)\nextern size: List<\nstate ready: Bool = a > b",
            SyntaxKind::State,
            "state ready: Bool = a > b",
        ),
        (
            "@fret(1)\nextern size: List<\n  Map<Number>,\nstate ready: Bool = true",
            SyntaxKind::State,
            "state ready: Bool = true",
        ),
        (
            "@fret(1)\n@future {\ntemplate Healthy {}",
            SyntaxKind::Template,
            "template Healthy {}",
        ),
    ] {
        let parsed = parse(source);
        assert_lossless(&parsed, source);
        assert_eq!(parsed.diagnostics().len(), 1, "{:?}", parsed.diagnostics());
        assert!(parsed.diagnostics()[0].inferred);
        let root = parsed.root();
        let healthy = root.children().last().unwrap();
        assert_eq!(healthy.kind(), kind);
        assert_eq!(healthy.text(), text);
        assert!(root.children().nth(1).unwrap().children_with_tokens().any(|element| {
            element.kind() == SyntaxKind::Missing || matches!(element, SyntaxElement::Node(node)
                if node.descendants().any(|nested| ast::token(&nested, SyntaxKind::Missing).is_some_and(|token| token.range().is_empty())))
        }));
    }

    for source in [
        "@fret(1)\nextern size: List<\n Map<Number>,\n state,\n>\nstate ready: Bool = true",
        "@fret(1)\n@future {\ntemplate Opaque {}\n}\ntemplate Healthy {}",
    ] {
        let parsed = parse(source);
        assert!(parsed.is_ok(), "{:?}", parsed.diagnostics());
        assert_lossless(&parsed, source);
        assert_eq!(parsed.root().children().count(), 3);
    }
}

#[test]
fn dense_sources_bound_lexer_storage_and_incremental_edits_match_cold() {
    let limits = ParseLimits::default();
    let prefix = "@fret(1)\ntemplate Good { width: a; }\n";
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
fn duplicate_slot_arguments_keep_spans_and_relay_argument_count() {
    let source = "slot item(relay: true, relay: true)";
    let parsed = parse_body_item(source);
    assert_lossless(&parsed, source);
    let args: Vec<_> = parsed
        .root()
        .descendants()
        .filter(|node| node.kind() == SyntaxKind::SlotHeadArg)
        .collect();
    assert_eq!(args.len(), 2);
    assert_eq!(args[0].text(), "relay: true");
    assert_eq!(args[1].text(), "relay: true");
    let duplicate = &parsed.diagnostics()[0];
    assert_eq!(duplicate.message, "duplicate slot argument");
    assert_eq!(
        duplicate.range.start as usize,
        source.rfind("relay").unwrap()
    );
    assert_eq!(parsed.diagnostics()[1].message, "relay requires leaf slot");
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
fn format_precision_reports_bidi_in_typed_and_opaque_payloads() {
    for (source, parse_fragment) in [
        ("f\"{hp:.\u{202e}2}\"", parse_expr as fn(&str) -> Parse),
        ("@future(f\"{hp:.\u{202e}2}\")", parse_body_item),
    ] {
        let parsed = parse_fragment(source);
        assert_lossless(&parsed, source);
        let offset = source.find('\u{202e}').unwrap() as u32;
        assert!(parsed.diagnostics().iter().any(|diagnostic| {
            diagnostic.code == DiagnosticCode::BidiControlCharacter
                && diagnostic.range == TextRange::new(offset, offset + 3)
        }));
    }
}

#[test]
fn interpolation_fragments_use_format_tokens() {
    for (source, expression) in [
        ("hp:.2", SyntaxKind::NameExpr),
        ("ok ? a : b:.2", SyntaxKind::TernaryExpr),
        ("{ok ? a : b:.2}", SyntaxKind::TernaryExpr),
    ] {
        let parsed = parse_interpolation(source);
        assert!(parsed.is_ok(), "{:?}", parsed.diagnostics());
        assert_lossless(&parsed, source);
        let interpolation = parsed.root().children().next().unwrap();
        assert_eq!(interpolation.kind(), SyntaxKind::Interpolation);
        assert_eq!(interpolation.children().next().unwrap().kind(), expression);
        assert_eq!(
            ast::token(&interpolation, SyntaxKind::FmtColon)
                .unwrap()
                .text(),
            ":"
        );
        assert_eq!(
            ast::token(&interpolation, SyntaxKind::FmtPrecision)
                .unwrap()
                .text(),
            ".2"
        );
    }
}

#[test]
fn nullable_turbofish_preserves_interpolation_precision_tokens() {
    use SyntaxKind as K;

    for (expression, kind, question_count) in [
        ("scale::<Int?>(1)", K::CallExpr, 1),
        ("scale::<List<Int?>?>(1)", K::CallExpr, 2),
        ("ok ? scale::<Int?>(1) : 0", K::TernaryExpr, 2),
        (
            "value < limit ? scale::/* type */<Int?>(1) : 0",
            K::TernaryExpr,
            2,
        ),
    ] {
        let source = format!("@fret(1)\nconst label: String = f\"{{{expression}:.2}}\"\n");
        let lexed = lexer::lex(&source, ParseLimits::default());
        assert!(
            lexed.diagnostics.is_empty(),
            "{source}: {:?}",
            lexed.diagnostics
        );
        assert_eq!(
            lexed
                .tokens
                .iter()
                .filter(|token| token.kind == K::Question)
                .count(),
            question_count
        );
        assert_eq!(
            lexed
                .tokens
                .iter()
                .filter(|token| token.kind == K::FmtColon)
                .count(),
            1,
            "{source}"
        );

        let parsed = parse(&source);
        assert_lossless(&parsed, &source);
        assert!(parsed.is_ok(), "{source}: {:?}", parsed.diagnostics());
        let interpolation = parsed
            .root()
            .descendants()
            .find(|node| node.kind() == K::Interpolation)
            .unwrap();
        assert_eq!(interpolation.children().next().unwrap().kind(), kind);
        assert_eq!(ast::token(&interpolation, K::FmtColon).unwrap().text(), ":");
        assert_eq!(
            ast::token(&interpolation, K::FmtPrecision).unwrap().text(),
            ".2"
        );
    }
}

#[test]
fn typed_directive_checks_owner_and_form() {
    use DirectiveOwner::*;
    for (source, owner, standalone, valid) in [
        ("@forward(width, x)", Node, false, false),
        ("@forward(width, x)", Module, false, false),
        ("@forward(width, x)", Node, true, false),
        ("@story(\"id(with braces {})\")", Module, true, true),
        ("@story(\"id\")", Node, true, false),
        ("@story(\"id\")", Module, false, false),
        ("@a11y { role: \"button\"; }", Node, true, false),
        ("@a11y { role: \"button\"; }", Module, true, false),
        ("@a11y()", Node, true, false),
        ("@a11y()", Node, false, false),
        ("@when(true) { opacity: 1; }", Style, true, false),
        ("@shortcut(\"Ctrl+S\", save)", Keymap, true, true),
        ("@future(f\"{hp:.2}\") { any {} }", Module, true, true),
    ] {
        let parsed = parse_directive(source, owner, standalone);
        assert_lossless(&parsed, source);
        assert_eq!(
            parsed.is_ok(),
            valid,
            "{source} {owner:?}: {:?}",
            parsed.diagnostics()
        );
        if !valid {
            assert!(
                parsed
                    .diagnostics()
                    .iter()
                    .any(|diagnostic| diagnostic.code == DiagnosticCode::InvalidDirective)
            );
        }
    }
}

#[test]
fn incremental_reuses_unchanged_nested_properties() {
    fn property(p: &Parse, prefix: &str) -> SyntaxNode {
        p.root()
            .descendants()
            .find(|n| n.kind() == SyntaxKind::Property && n.text().starts_with(prefix))
            .unwrap()
    }
    let source = "@fret(1)\ntemplate Example {\nbox {\nwidth: 20px\nheight: 30px\n}\n}\n";
    let before = parse(source);
    let offset = source.find("20px").unwrap() as u32;
    let after = reparse_incremental(
        &before,
        TextEdit {
            range: TextRange::new(offset, offset + 2),
            replacement: "400".into(),
        },
    );
    assert!(after.is_ok());
    assert_eq!(after.root().green(), parse(after.source()).root().green());
    assert!(std::sync::Arc::ptr_eq(
        property(&before, "height").green(),
        property(&after, "height").green()
    ));
    assert_eq!(
        property(&after, "height").range().start,
        property(&before, "height").range().start + 1
    );
}

#[test]
fn adversarial_nested_blocks_and_expression_spines() {
    let input = format!(
        "@fret(1)\ntemplate Foo {{ {}box {{}}{} }}",
        "@when(true) {".repeat(1000),
        "}".repeat(1000)
    );
    let p = parse(&input);
    assert!(!p.is_ok());
    assert_lossless(&p, &input);
    let input = format!(
        "{}x{}{}",
        "(x + ".repeat(100),
        " + x".repeat(120),
        ")".repeat(100)
    );
    let p = parse_expr(&input);
    assert!(!p.is_ok());
    assert_lossless(&p, &input);
}

#[test]
fn malformed_syntax_mutations_are_bounded_and_lossless() {
    // Generated valid UTF-8, including characters invalid in Fret syntax.
    let symbols = [
        "a", "\r", "\n", "😀", "中", "\"", "\\", "{", "}", "[", "]", "(", ")", "?", ":", "-", "@",
        "/", "*", "#", "f\"", "r#\"", "$(", "...", "1e-", "&", "\u{202e}",
    ];
    let mut seed = 71u64;
    for _ in 0..1500 {
        let mut source = String::from("@fret(1)\ntemplate Foo {\n");
        for _ in 0..64 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            source.push_str(symbols[(seed >> 32) as usize % symbols.len()]);
        }
        let p = parse(&source);
        assert_lossless(&p, &source);
        assert!(p.diagnostics().len() <= ParseLimits::default().max_errors);
        for parser in [
            parse_expr as fn(&str) -> Parse,
            parse_selector,
            parse_body_item,
        ] {
            let fragment = &source["@fret(1)\ntemplate Foo {\n".len()..];
            assert_lossless(&parser(fragment), fragment);
        }
    }
}

#[test]
fn fragment_directives_and_lexical_boundaries() {
    let src = "@theme(palette: \"dark\")";
    assert!(parse_directive(src, DirectiveOwner::Theme, false).is_ok());
    assert!(!parse_directive(src, DirectiveOwner::Node, false).is_ok());
    let source =
        "/// 文档\r\n// line\n/* -- /* inner */ -- */ -1e-3px #abcg #123456789 f\"{a ? b : c:.2}\"";
    let lexed = lexer::lex(source, ParseLimits::default());
    let tokens: Vec<_> = lexed
        .tokens
        .iter()
        .map(|t| {
            (
                t.kind,
                &source[t.range.start as usize..t.range.end as usize],
            )
        })
        .collect();
    assert!(tokens.contains(&(SyntaxKind::DocComment, "/// 文档")));
    assert!(tokens.contains(&(SyntaxKind::Newline, "\r\n")));
    assert!(tokens.contains(&(SyntaxKind::BlockComment, "/* -- /* inner */ -- */")));
    assert!(tokens.contains(&(SyntaxKind::Minus, "-")));
    assert!(tokens.contains(&(SyntaxKind::NumCandidate, "1e-3px")));
    assert!(tokens.contains(&(SyntaxKind::ErrorToken, "#abcg")));
    assert!(tokens.contains(&(SyntaxKind::ErrorToken, "#123456789")));
    assert!(tokens.contains(&(SyntaxKind::FmtColon, ":")));
    assert!(tokens.contains(&(SyntaxKind::FmtPrecision, ".2")));
    assert_eq!(
        tokens.iter().map(|(_, text)| *text).collect::<String>(),
        source
    );
    assert_eq!(std::mem::size_of::<SyntaxKind>(), 2);
    assert_eq!(std::mem::size_of::<GreenToken>(), 8);
}

#[test]
fn incremental_revision_and_contextual_tokens() {
    let source = "\u{feff}@fret(1)\r\n// 😀\ntemplate T { param rows: List<List<Int>>=[]\n box { width: $(k-2.foo)\n text(f\"{x:.2 /* } */}\") export @part(caption) } }";
    let original = parse(source);
    assert!(original.is_ok(), "{:?}", original.diagnostics());
    for (old, new) in [
        ("1)", "2)"),
        ("1)", "99999999999999999999999)"),
        ("1)", "01)"),
        ("2.foo", "1e-2"),
        ("List<Int>>=", "List<Int>> ="),
        (".2", ".19"),
        ("export @", "\n export @"),
        ("😀", "世界"),
        ("/* } */", "/* } \n */"),
    ] {
        let start = source.find(old).unwrap();
        let end = start + old.len();
        let mut expected = source.to_owned();
        expected.replace_range(start..end, new);
        let incremental = reparse_incremental(
            &original,
            TextEdit {
                range: TextRange::new(start as u32, end as u32),
                replacement: new.into(),
            },
        );
        let cold = parse(&expected);
        assert_lossless(&incremental, &expected);
        assert_eq!(incremental.revision(), cold.revision(), "{old} -> {new}");
        assert_eq!(
            incremental.root().green(),
            cold.root().green(),
            "{old} -> {new}"
        );
        assert_eq!(
            incremental.diagnostics(),
            cold.diagnostics(),
            "{old} -> {new}"
        );
        assert_eq!(incremental.checkpoints(), cold.checkpoints());
    }
}
