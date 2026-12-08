use std::fmt::Write;

use fret_data::{BlueprintNode, UiBlueprint};

#[derive(Default)]
pub(super) struct Attributes {
    docs: Vec<String>,
    deprecated: Option<String>,
}

impl Attributes {
    pub fn new(blueprint: &UiBlueprint, node: &BlueprintNode) -> Self {
        let docs = blueprint
            .source_snapshot(node.span.file_id)
            .map_or_else(Vec::new, |snapshot| {
                leading_docs(snapshot.bytes(), node.span.start)
            });
        let deprecated = node
            .prop("@deprecated:note")
            .or_else(|| node.prop("@deprecated"))
            .map(|entry| entry.as_str().unwrap_or_default().to_owned());
        Self { docs, deprecated }
    }

    pub fn render(&self, out: &mut String, indent: &str) {
        for line in &self.docs {
            let _ = writeln!(out, "{indent}{line}");
        }
        if let Some(note) = &self.deprecated {
            if note.is_empty() {
                let _ = writeln!(out, "{indent}#[deprecated]");
            } else {
                let _ = writeln!(out, "{indent}#[deprecated(note = {note:?})]");
            }
        }
    }
}

fn leading_docs(source: &[u8], start: usize) -> Vec<String> {
    let Some(prefix) = source.get(..start) else {
        return Vec::new();
    };
    let mut lines = prefix.rsplit(|&byte| byte == b'\n');
    let indent = lines.next().unwrap_or_default();
    if !indent.iter().all(|byte| matches!(byte, b' ' | b'\t')) {
        return Vec::new();
    }
    let mut offset = start - indent.len();
    let mut docs = Vec::new();
    for line in lines {
        offset -= line.len() + 1;
        let Ok(line) = std::str::from_utf8(line) else {
            break;
        };
        let trimmed = line.trim_start_matches([' ', '\t', '\u{feff}']);
        let Some(text) = trimmed.trim_end_matches('\r').strip_prefix("///") else {
            break;
        };
        let comment = offset + line.len() - trimmed.len();
        if (text.contains("*/") && source[..comment].windows(2).any(|bytes| bytes == b"/*")
            || text.contains('"')
                && source[..comment]
                    .windows(2)
                    .any(|bytes| matches!(bytes, b"r\"" | b"r#")))
            && !is_doc_trivia(&source[..comment])
        {
            break;
        }
        docs.push(if text.starts_with('/') {
            format!("/// {text}")
        } else {
            format!("///{text}")
        });
    }
    docs.reverse();
    docs
}

// The source and declaration boundary have already been checked. A comment
// line can only belong to a multiline token if a line in the run closes it.
// Ask the Fret lexer through fret-data to disambiguate such a line. At the
// comment offset, a backtick is an unexpected character in normal mode.
fn is_doc_trivia(prefix: &[u8]) -> bool {
    let Ok(prefix) = std::str::from_utf8(prefix) else {
        return false;
    };
    let mut probe = String::with_capacity(prefix.len() + 1);
    probe.push_str(prefix);
    probe.push('`');
    fret_data::parse_blueprint(&probe).is_err_and(|error| {
        error.diagnostics.iter().any(|diagnostic| {
            diagnostic.span.start == prefix.len() && diagnostic.message == "unexpected character"
        })
    })
}
