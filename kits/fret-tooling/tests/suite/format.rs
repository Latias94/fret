use fret_tooling::{
    Source,
    format::{
        FormatOptions, format_edits, format_edits_with_options, format_source,
        format_source_with_options,
    },
};

const SPEC: &str = include_str!("../../../../docs/fret-language-spec.md");

#[test]
fn specification_examples_match_the_compiler_formatter_byte_for_byte() {
    let mut examples = 0;
    for block in SPEC.split("\n```fret\n").skip(1) {
        let (source, _) = block.split_once("\n```").unwrap();
        let source = format!("{source}\n");
        for text in [source.clone(), source.replace('\n', "\r\n")] {
            for line_width in [40, 100, 160] {
                let options = FormatOptions {
                    line_width,
                    ..FormatOptions::default()
                };
                let expected = fret_compiler::format_source_with_options(&text, options).unwrap();
                assert_eq!(
                    format_source_with_options(&text, options).unwrap(),
                    expected
                );
                let edits = format_edits_with_options(&text, options).unwrap();
                let doc = Source::new("example.fret", &text);
                assert_eq!(doc.apply(doc.version(), &edits).unwrap().text(), expected);
                assert!(
                    format_edits_with_options(&expected, options)
                        .unwrap()
                        .is_empty()
                );
            }
        }
        examples += 1;
    }
    assert_eq!(examples, 3);
}

#[test]
fn preserves_utf8_comment_bytes_and_crlf_while_applying_format_edits() {
    let source =
        "\u{feff}@fret(1)\r\n// résumé 🐿\r\nexport component Main() {text(\"héllo\",w:32dp)}\r\n";
    let expected = fret_compiler::format_source(source).unwrap();
    assert!(expected.contains("// résumé 🐿"));
    assert!(expected.starts_with('\u{feff}'));
    let edits = format_edits(source).unwrap();
    assert!(!edits.is_empty());
    let doc = Source::new("example.fret", source);
    assert_eq!(doc.apply(doc.version(), &edits).unwrap().text(), expected);
    assert_eq!(format_source(source).unwrap(), expected);
}

#[test]
fn damaged_and_unknown_revisions_have_the_compilers_behavior() {
    for input in [
        "@fret(1)\nexport component Main( {",
        "@fret(99)\nunknown future syntax\n",
    ] {
        assert_eq!(format_source(input), fret_compiler::format_source(input));
    }
}
