//! Generative incremental UTF-16 editor & LSP tooling fuzzer asserting exact equivalence
//! between `fret_syntax::reparse_incremental` and cold `fret_syntax::parse`, plus UTF-16
//! roundtrips and panic-free `fret_tooling` completion/hover/format operations.

use fret_syntax::{
    Position as SyntaxPos, TextEdit as SyntaxEdit, TextRange, parse, reparse_incremental,
};
use fret_tooling::{
    DocumentIndex, Position as ToolingPos, Source, TextEdit as ToolingEdit,
    catalog::TagScope,
    format_edits,
    semantic::{complete, hover},
    source_diagnostics, standard_descriptor_catalog,
};

use crate::MAX_INPUT_BYTES;

/// Summary of one [`lsp_incremental`] fuzz execution.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LspIncrementalReport {
    /// Incremental UTF-16 edits applied and checked against cold parse.
    pub edits_applied: usize,
    /// Tooling completion/hover/format probes executed.
    pub tooling_probes: usize,
}

const INITIAL_DOC: &str = "@fret(1)\r\n\
// BiDi שלום + emoji 🚀👩🏽‍💻 + CJK 中文\r\n\
@tokens {\r\n\
    accent: #3b82f6;\r\n\
}\r\n\
state count: Int = 1\n\
template Panel {\n\
    box &root {\n\
        width: 100%;\n\
        text {\n\
            value: f\"Hi 🚀 {count}\";\n\
        }\n\
    }\n\
}\n";

fn snippet_for(tag: u8) -> &'static str {
    match tag % 14 {
        0 => "",
        1 => " ",
        2 => "\n",
        3 => "\r\n",
        4 => "🚀",
        5 => "👩🏽‍💻",
        6 => "שלום",
        7 => "中文",
        8 => "padding: 8px;\n",
        9 => "button &cta { value: \"Go\"; }\n",
        10 => "/* unclosed",
        11 => "state x: Int = ",
        12 => "@tokens { gap: 4px; }\n",
        _ => "})];",
    }
}

/// Applies a sequence of UTF-16 incremental document edits, asserting byte-for-byte green-tree
/// and diagnostic equivalence between incremental reparse and cold parse, UTF-16 line-index
/// roundtrips, and panic-free `fret-tooling` queries.
pub fn lsp_incremental(input: &[u8]) -> Option<LspIncrementalReport> {
    if input.len() > MAX_INPUT_BYTES || input.is_empty() {
        return None;
    }

    let mut current_text = INITIAL_DOC.to_owned();
    let mut prev_parse = parse(&current_text);
    let mut tooling_source = Source::new("file:///fuzz.fret", &current_text);
    let mut report = LspIncrementalReport::default();

    let mut cursor = 0usize;
    while cursor + 4 <= input.len() && report.edits_applied < 32 {
        let line_a = input[cursor];
        let col_a = input[cursor + 1];
        let span_len = input[cursor + 2];
        let snippet_tag = input[cursor + 3];
        cursor += 4;

        let line_count = current_text.bytes().filter(|&b| b == b'\n').count() + 1;
        let start_line = usize::from(line_a) % line_count;
        let start_utf16_col = usize::from(col_a % 48);

        // Compute UTF-16 clamped start offset via `fret_tooling::Source` (matching fret-lsp).
        let start_byte = tooling_source
            .clamped_byte_offset(ToolingPos {
                line: start_line,
                character: start_utf16_col,
            })
            .unwrap_or(current_text.len());

        // Advance end_byte along valid UTF-8 char boundaries from start_byte.
        let mut end_byte = start_byte;
        for ch in current_text[start_byte..]
            .chars()
            .take(usize::from(span_len % 12))
        {
            end_byte += ch.len_utf8();
        }
        assert!(current_text.is_char_boundary(start_byte));
        assert!(current_text.is_char_boundary(end_byte));

        // Verify fret_syntax::LineIndex UTF-16 roundtrip at start_byte and end_byte.
        let line_index = prev_parse.line_index();
        for &offset in &[start_byte, end_byte] {
            let off_u32 = u32::try_from(offset).expect("bounded fuzz doc fits in u32");
            if let Some(pos) = line_index.utf16_position(off_u32) {
                let back = line_index
                    .utf16_offset(SyntaxPos {
                        line: pos.line,
                        column: pos.column,
                    })
                    .expect("utf16_position must map back through utf16_offset");
                // Allow CRLF middle-of-sequence normalization to CR start.
                let is_mid_crlf = offset > 0
                    && current_text.as_bytes().get(offset - 1) == Some(&b'\r')
                    && current_text.as_bytes().get(offset) == Some(&b'\n');
                if is_mid_crlf {
                    assert_eq!(back as usize, offset - 1);
                } else {
                    assert_eq!(back as usize, offset);
                }
            }
        }

        let replacement = snippet_for(snippet_tag);
        let next_len = current_text.len() - (end_byte - start_byte) + replacement.len();
        if next_len > MAX_INPUT_BYTES {
            break;
        }

        let syntax_edit = SyntaxEdit {
            range: TextRange::new(start_byte as u32, end_byte as u32),
            replacement: replacement.to_owned(),
        };
        let incremental = reparse_incremental(&prev_parse, syntax_edit);

        let mut expected_text = String::with_capacity(next_len);
        expected_text.push_str(&current_text[..start_byte]);
        expected_text.push_str(replacement);
        expected_text.push_str(&current_text[end_byte..]);

        let cold = parse(&expected_text);

        // Core incremental-vs-cold equivalence invariants.
        assert_eq!(incremental.source(), expected_text);
        assert_eq!(incremental.lossless_print(), expected_text);
        assert_eq!(
            incremental.root().green(),
            cold.root().green(),
            "incremental green tree diverged from cold parse after edit {start_byte}..{end_byte}",
        );
        assert_eq!(
            incremental.diagnostics(),
            cold.diagnostics(),
            "incremental diagnostics diverged from cold parse",
        );

        let next_source = tooling_source
            .apply(
                tooling_source.version(),
                &[ToolingEdit {
                    start: start_byte,
                    end: end_byte,
                    replacement: replacement.to_owned(),
                }],
            )
            .expect("valid char-boundary edit must apply to tooling Source");
        assert_eq!(next_source.text(), expected_text);

        current_text = expected_text;
        prev_parse = incremental;
        tooling_source = next_source;
        report.edits_applied += 1;

        // Periodically probe fret-tooling diagnostics, completion, hover, and formatter.
        if report.edits_applied % 4 == 1 {
            let probe_byte = start_byte.min(current_text.len());
            let probe_byte = if current_text.is_char_boundary(probe_byte) {
                probe_byte
            } else {
                0
            };
            let pos = tooling_source.position(probe_byte).unwrap_or(ToolingPos {
                line: 0,
                character: 0,
            });
            let doc_index = DocumentIndex::new("file:///fuzz.fret", &current_text);
            let catalog = standard_descriptor_catalog();
            let scope = TagScope::default();
            let _ = source_diagnostics(&doc_index, &catalog, &scope);
            let _ = complete(&doc_index, &catalog, &scope, pos);
            let _ = hover(&doc_index, &catalog, &scope, pos);
            let _ = format_edits(&current_text);
            report.tooling_probes += 1;
        }
    }

    Some(report)
}
