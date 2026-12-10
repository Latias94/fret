use fret_syntax::{parse, parse_body_item};
use fret_tooling::format::{
    FormatError, FormatOptions, format_edits, format_edits_with_options, format_fragment,
    format_source, format_source_with_options,
};
use fret_tooling::{Position, Source, TextEdit};

const SPEC: &str = include_str!("../../../../docs/fret-language-spec.md");

#[test]
fn formats_multiline_node_match_patterns() {
    let fixture =
        include_str!("../../../../crates/fret-syntax/tests/fixtures/multiline_match_node.fret")
            .replace("\r\n", "\n");
    for input in [fixture.clone(), fixture.replace('\n', "\r\n")] {
        for line_width in [35, 100] {
            let options = FormatOptions {
                line_width,
                ..Default::default()
            };
            let formatted = format_source_with_options(&input, options).unwrap();
            assert!(parse(&formatted).is_ok());
            assert_valid_edits(
                &Source::new("match.fret", &input),
                &format_edits_with_options(&input, options).unwrap(),
                &formatted,
            );
            assert!(
                format_edits_with_options(&formatted, options)
                    .unwrap()
                    .is_empty()
            );
        }
    }
}

#[test]
fn wraps_single_payload_binders_without_changing_their_tree() {
    let input = concat!(
        "@fret(1)\n",
        "template Main {\n",
        "    box {\n",
        "        on resize(very_long_payload_binder) => emit save()\n",
        "        match (phase) { Ready(very_long_pattern_binder) => {} }\n",
        "    }\n",
        "}\n",
    );
    let options = FormatOptions {
        line_width: 24,
        ..Default::default()
    };
    let formatted = format_source_with_options(input, options).unwrap();
    assert!(formatted.contains("resize(\n"), "{formatted}");
    assert!(formatted.contains("Ready(\n"), "{formatted}");
    assert_eq!(
        format_source_with_options(&formatted, options).unwrap(),
        formatted
    );
}

#[test]
fn preserves_nullable_turbofish_in_format_interpolations() {
    let input = "@fret(1)\nconst label:String=f\"{scale::<List<Int?>?>(1):.2} {ok ? scale::<Int?>(1) : 0:.2}\"\n";
    let expected = "@fret(1)\nconst label: String = f\"{scale::<List<Int?>?>(1):.2} {ok ? scale::<Int?>(1) : 0:.2}\"\n";
    assert_eq!(format_source(input).unwrap(), expected);
    assert!(format_edits(expected).unwrap().is_empty());
}

#[test]
fn separates_numeric_candidates_from_postfix_field_dots() {
    for number in ["1_000", "1e+2"] {
        let input = format!("@fret(1)\nconst size:Int={number}   .value\n");
        let expected = format!("@fret(1)\nconst size: Int = {number} .value\n");
        assert_eq!(format_source(&input).unwrap(), expected);
        assert!(format_edits(&expected).unwrap().is_empty());
    }
}

#[test]
fn preserves_bom_at_byte_zero_without_spacing_before_the_header() {
    for newline in ["\n", "\r\n"] {
        let input = format!("\u{feff}  @fret(1){newline}const size:Int=1{newline}");
        let expected = format!("\u{feff}@fret(1){newline}const size: Int = 1{newline}");
        assert_eq!(format_source(&input).unwrap(), expected);
        let edits = format_edits(&input).unwrap();
        assert!(edits.iter().all(|edit| edit.start >= '\u{feff}'.len_utf8()));
        assert_valid_edits(&Source::new("bom.fret", &input), &edits, &expected);
        assert!(format_edits(&expected).unwrap().is_empty());
    }
}

#[test]
fn formats_pre_freeze_syntax_with_stable_normalized_trees_and_edits() {
    use fret_syntax::{
        SyntaxKind as K,
        ast::{self, AstNode},
    };

    let fixture = include_str!("../../../../crates/fret-syntax/tests/fixtures/pre_freeze.fret")
        .replace("\r\n", "\n");
    for input in [fixture.clone(), fixture.replace('\n', "\r\n")] {
        for line_width in [34, 60, 100, 180] {
            let options = FormatOptions {
                line_width,
                ..Default::default()
            };
            let formatted = format_source_with_options(&input, options)
                .unwrap_or_else(|err| panic!("width {line_width}: {err}"));
            let parsed = parse(&formatted);
            assert!(parsed.is_ok(), "{:?}", parsed.diagnostics());
            assert_eq!(parsed.lossless_print(), formatted);
            assert_eq!(
                format_source_with_options(&formatted, options).unwrap(),
                formatted
            );
            assert_valid_edits(
                &Source::new("pre_freeze.fret", &input),
                &format_edits_with_options(&input, options).unwrap(),
                &formatted,
            );
            assert!(
                format_edits_with_options(&formatted, options)
                    .unwrap()
                    .is_empty()
            );
            for fragment in [
                "export(package)",
                "Choices<T> = List<",
                "from Idle | Pending -> Active | Ready",
                "play motion::pulse",
                "export @part(caption)",
                "...root",
                "request: revision",
                "...base,",
                "auto: 1",
                "choose::<",
                "@deprecated(",
            ] {
                assert!(
                    formatted.contains(fragment),
                    "Missing {fragment:?} at width {line_width}: {formatted}"
                );
            }
            let cards: Vec<_> = parsed
                .root()
                .descendants()
                .filter_map(ast::Node::cast)
                .filter(|node| {
                    node.name()
                        .is_some_and(|name| name.syntax().text() == "Card")
                })
                .collect();
            assert_eq!(cards.len(), 3);
            assert_eq!(cards[0].syntax().text().trim(), "Card()");
            assert_eq!(cards[1].syntax().text().trim(), "Card() {}");
            assert!(ast::token(cards[2].syntax(), K::LBrace).is_some());
            assert_eq!(
                cards[2]
                    .items()
                    .map(|item| item.syntax().kind())
                    .collect::<Vec<_>>(),
                [K::StandaloneLeaf]
            );

            let part = parsed
                .root()
                .descendants()
                .find_map(ast::ExportPart::cast)
                .unwrap();
            assert_eq!(
                part.doc_comments()[0].text(),
                "/// Public caption endpoint."
            );
        }
    }
}

#[test]
fn wraps_known_directives_and_preserves_opaque_directives() {
    let source = concat!(
        "@fret(1)\ntemplate Main {\n",
        "    box export @part(primary-action, styles: [paint, typography]) ",
        "@material(surface_material, params: {roughness: 1}) ",
        "@virtual(adapter: \"virtual-viewport\", when: enabled) ",
        "@extension(  raw   [a, { b }] ) {}\n}\n",
    );
    let options = FormatOptions {
        line_width: 34,
        indent_width: 4,
    };
    assert!(parse(source).is_ok());
    let formatted = format_source_with_options(source, options).unwrap();
    for fragment in [
        "@part(\n",
        "primary-action,\n",
        "styles:",
        "@material(\n",
        "@virtual(\n",
        "when: enabled\n",
        "@extension(  raw   [a, { b }] )",
    ] {
        assert!(formatted.contains(fragment), "{fragment:?}: {formatted}");
    }
    assert!(parse(&formatted).is_ok());
    assert_eq!(
        format_source_with_options(&formatted, options).unwrap(),
        formatted
    );
}

#[test]
fn deletes_only_the_changed_gap_prefix_in_lf_and_crlf_documents() {
    for newline in ["\n", "\r\n"] {
        let first = format!("@fret(1){newline}template Main {{{newline}    box {{}}");
        let source = format!("{first} {newline}{newline}{newline}    box {{}}{newline}}}{newline}");
        let edits = format_edits(&source).unwrap();
        assert_eq!(
            edits,
            [TextEdit {
                start: first.len(),
                end: first.len() + 1 + newline.len(),
                replacement: String::new()
            }]
        );
    }
}

#[test]
fn rejects_excessive_indent_and_expanded_output() {
    let options = FormatOptions {
        indent_width: usize::MAX,
        ..Default::default()
    };
    assert_eq!(
        format_source_with_options("@fret(1)\ntemplate Main { box {} }\n", options),
        Err(FormatError::IndentLimit)
    );
    let literal = "x".repeat(fret_syntax::ParseLimits::default().max_bytes as usize - 64);
    let input = format!("@fret(1)\ntemplate Main {{box{{text:\"{literal}\"}}}}");
    let options = FormatOptions {
        indent_width: 32,
        ..Default::default()
    };
    assert_eq!(
        format_source_with_options(&input, options),
        Err(FormatError::OutputLimit)
    );
}

fn assert_valid_edits(source: &Source, edits: &[TextEdit], expected: &str) {
    assert!(
        edits
            .windows(2)
            .all(|pair| { pair[0].start < pair[1].start && pair[0].end <= pair[1].start })
    );
    for edit in edits {
        for offset in [edit.start, edit.end] {
            assert_eq!(
                source
                    .position(offset)
                    .and_then(|position| source.byte_offset(position)),
                Some(offset),
                "{edit:?}"
            );
        }
        assert_ne!(&source.text()[edit.start..edit.end], edit.replacement);
        assert!(edit.start > 0 || edit.end < source.text().len());
    }
    assert_eq!(
        source.apply(source.version(), edits).unwrap().text(),
        expected
    );
}

#[test]
fn formats_specification_examples() {
    let spec = SPEC.replace("\r\n", "\n");
    let section = spec
        .split_once("## 5. Normative examples\n")
        .unwrap()
        .1
        .split_once("## 6.")
        .unwrap()
        .0;
    let mut blocks = section.split("\n```fret\n");
    let mut prefix = blocks.next().unwrap();
    let mut count = 0;
    for block in blocks {
        let name = prefix.trim_end().lines().last().unwrap();
        let (proof, rest) = block.split_once("\n```").unwrap();
        let input = &block[..proof.len() + 1];
        let parsed = parse(input);
        assert!(parsed.is_ok(), "{name}: {:?}", parsed.diagnostics());
        assert_eq!(parsed.root().lossless_print(), input, "{name}");
        let output = format_source(input).unwrap_or_else(|error| panic!("{name}: {error}"));
        let parsed = parse(&output);
        assert!(parsed.is_ok(), "{name}: {:?}", parsed.diagnostics());
        assert_eq!(parsed.root().lossless_print(), output, "{name}");
        assert_eq!(format_source(&output).unwrap(), output, "{name}");
        let edits = format_edits(input).unwrap();
        assert_valid_edits(&Source::new(name, input), &edits, &output);
        assert!(format_edits(&output).unwrap().is_empty(), "{name}");
        let narrow = FormatOptions {
            line_width: 35,
            ..FormatOptions::default()
        };
        let wrapped = format_source_with_options(input, narrow)
            .unwrap_or_else(|error| panic!("{name} at width 35: {error}"));
        assert!(parse(&wrapped).is_ok(), "{name}");
        assert!(
            format_edits_with_options(&wrapped, narrow)
                .unwrap()
                .is_empty()
        );
        prefix = rest;
        count += 1;
    }
    assert_eq!(count, 5);
}

#[test]
fn breaks_only_delimited_lists_and_preserves_indivisible_syntax() {
    let source = concat!(
        "@fret(1)\n",
        "template Main { View &root(text: f\"{  amount  :.2} 🦊\", ",
        "sizes: [1234px,5678px], options:{long_field:$(app::font.size-2xs),second:-4px}) {\n",
        "  min-width:$(env.vw)-1px + 2px\n",
        "  style (.app-theme:hover:not(.cold, .disabled)) { text:r#\"keep  \n 字\"# }\n",
        "} }\n",
    );
    let options = FormatOptions {
        line_width: 35,
        indent_width: 2,
    };
    let output = format_source_with_options(source, options).unwrap();
    assert!(parse(&output).is_ok());
    assert!(
        output.contains("View &root(\n    text: f\"{  amount  :.2} 🦊\",\n"),
        "{output}"
    );
    assert!(output.contains("sizes: [1234px, 5678px],"), "{output}");
    assert!(output.contains("second: -4px,\n    },\n  ) {"), "{output}");
    assert!(
        output.contains("min-width: $(env.vw) - 1px + 2px\n"),
        "{output}"
    );
    assert!(output.contains(".app-theme:hover:not(.cold, .disabled)"));
    assert!(output.contains("r#\"keep  \n 字\"#"));
    assert_eq!(
        format_source_with_options(&output, options).unwrap(),
        output
    );
    assert_valid_edits(
        &Source::new("test.fret", source),
        &format_edits_with_options(source, options).unwrap(),
        &output,
    );
}

#[test]
fn uses_hard_lines_and_keeps_attached_and_dangling_comments_in_place() {
    let input = concat!(
        "@fret(1)\n",
        "template Example {\n",
        "/// Parent comment\n\n",
        "/// A\n",
        "/// B\n",
        "View &one { width:1px; height:2px } // belongs to one\n",
        "\n",
        "// Parent comment\n",
        "View &two /* belongs to two\n  keep indented exactly */\n",
        "// dangling\n",
        "}\n",
    );
    let expected = concat!(
        "@fret(1)\n",
        "template Example {\n",
        "    /// Parent comment\n\n",
        "    /// A\n",
        "    /// B\n",
        "    View &one {\n",
        "        width: 1px;\n",
        "        height: 2px\n",
        "    } // belongs to one\n",
        "\n",
        "    // Parent comment\n",
        "    View &two /* belongs to two\n  keep indented exactly */\n",
        "    // dangling\n",
        "}\n",
    );
    assert_eq!(format_source(input).unwrap(), expected);
    assert_eq!(format_source(expected).unwrap(), expected);
}

#[test]
fn returns_minimal_byte_edits_with_crlf_and_utf16_boundaries() {
    let input = "@fret(1)\r\ntemplate Main {\r\n    View(text:\"中文🦊\",title:\"é\")\r\n}\r\n";
    let output = "@fret(1)\r\ntemplate Main {\r\n    View(text: \"中文🦊\", title: \"é\")\r\n}\r\n";
    let source = Source::new("test.fret", input);
    let edits = format_edits(input).unwrap();
    assert_eq!(format_source(input).unwrap(), output);
    assert_valid_edits(&source, &edits, output);
    assert_eq!(edits.len(), 3);
    assert!(
        edits
            .iter()
            .all(|edit| edit.start == edit.end && edit.replacement == " ")
    );
    assert_eq!(
        source.position(edits[1].start),
        Some(Position {
            line: 2,
            character: 21
        })
    );
}

#[test]
fn keeps_unchanged_line_endings_between_independent_whitespace_edits() {
    let input = "@fret(1)\r\ntemplate Main { View(text: r#\"a\nb\"#)  \r\n\tView\r\n}\r\n";
    let source = Source::new("test.fret", input);
    let output = format_source(input).unwrap();
    let edits = format_edits(input).unwrap();
    assert_valid_edits(&source, &edits, &output);
    assert!(output.contains("r#\"a\nb\"#"), "{output}");
    assert!(output.contains("\r\n    )\r\n    View\r\n"), "{output}");
    assert!(
        edits
            .iter()
            .all(|edit| !input[edit.start..edit.end].contains('\n'))
    );
}

#[test]
fn adds_a_broken_list_comma_before_the_elements_trailing_comment() {
    let input = "@fret(1)\ntemplate Main { View(text:\"label\" // keep with text\n) }";
    let output = format_source(input).unwrap();
    assert!(
        output.contains("        text: \"label\", // keep with text\n"),
        "{output}"
    );
    assert_eq!(format_source(&output).unwrap(), output);
}

#[test]
fn preserves_opaque_directives_and_rejects_damaged_or_unknown_revisions() {
    let opaque = "@future-ext( [ a,   $(token.a) ] ) {\n  arbitrary  { f\"{ unknown(  2 ) }\" }\n}";
    let valid = format!("@fret(1)\n{opaque}\ntemplate Main {{ View {{width:2px}} }}\n");
    let output = format_source(&valid).unwrap();
    assert!(output.contains(opaque));
    assert_eq!(format_source(&output).unwrap(), output);
    assert_valid_edits(
        &Source::new("test.fret", &valid),
        &format_edits(&valid).unwrap(),
        &output,
    );
    let invalid = valid.replace("View", "? View");
    assert!(matches!(
        format_source(&invalid),
        Err(FormatError::InvalidSyntax(_))
    ));
    let unknown = valid.replace("@fret(1)", "@fret(18446744073709551616)");
    assert_eq!(
        format_edits(&unknown),
        Err(FormatError::InvalidSyntax(
            fret_syntax::DiagnosticCode::UnsupportedGrammarRevision
        ))
    );
}

#[test]
fn prints_an_already_parsed_fragment_without_document_trivia() {
    let fragment = parse_body_item("View &row { width:1px; height:2px }\n");
    assert!(fragment.is_ok());
    assert_eq!(
        format_fragment(&fragment).unwrap(),
        "View &row {\n    width: 1px;\n    height: 2px\n}"
    );
}
