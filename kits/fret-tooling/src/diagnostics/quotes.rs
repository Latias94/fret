use fret_syntax::{SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken, decode_string_literal};

use super::*;

pub(super) fn suggest(
    index: &DocumentIndex,
    syntax: &fret_syntax::Diagnostic,
    diagnostic: &mut SourceDiagnostic,
) {
    let source = index.source();
    let start = syntax.range.start as usize;
    let end = syntax.range.end as usize;
    let Some(subject) = source.get(start..end) else {
        return;
    };
    let repair = match (syntax.code, syntax.message.as_str(), subject) {
        (DiagnosticCode::UnexpectedToken, "unexpected character", "'") => {
            single_quoted(source, start)
                .and_then(|(end, replacement)| string_edit(index, start, end, replacement, false))
        }
        (DiagnosticCode::UnterminatedString, _, _) => {
            let replacement = format!("{subject}\"");
            if subject.starts_with('"')
                && !subject.contains([')', ']', '}', ';'])
                && !subject.contains("//")
                && !subject.contains("/*")
            {
                string_edit(index, start, end, replacement, false)
            } else {
                None
            }
        }
        (DiagnosticCode::UnexpectedToken, "expected string", _) => {
            let bare = source[start..]
                .split(|ch: char| !ch.is_ascii_alphanumeric() && !"_-./@".contains(ch))
                .next()
                .unwrap_or_default();
            if bare.is_empty() || bare.contains("//") {
                None
            } else {
                string_edit(
                    index,
                    start,
                    start + bare.len(),
                    format!("\"{bare}\""),
                    true,
                )
            }
        }
        _ => return,
    };
    let help = match syntax.code {
        DiagnosticCode::UnterminatedString if subject.starts_with('r') => {
            "Close the raw string with `\"` followed by the same number of `#` as its opener"
        }
        DiagnosticCode::UnterminatedString => {
            "Close the string with a double quote before the line ends"
        }
        _ => "Use double quotes around the string",
    };
    if let Some(edit) = repair {
        diagnostic.suggest_edit(help, edit);
    } else {
        diagnostic.help = Some(help.into());
    }
}

fn single_quoted(source: &str, start: usize) -> Option<(usize, String)> {
    let tail = source.get(start + 1..)?.split(['\r', '\n']).next()?;
    let (body, _) = tail.split_once('\'')?;
    if body.contains('\\') || body.contains("//") || body.contains("/*") {
        return None;
    }
    Some((
        start + body.len() + 2,
        format!("\"{}\"", body.replace('"', "\\\"")),
    ))
}

fn string_edit(
    index: &DocumentIndex,
    start: usize,
    end: usize,
    replacement: String,
    declaration: bool,
) -> Option<TextEdit> {
    decode_string_literal(&replacement)?;
    let range = TextRange::new(start as u32, (start + replacement.len()) as u32);
    let edit = TextEdit {
        start,
        end,
        replacement,
    };
    let source = Source::new(index.uri(), index.source());
    let candidate = source
        .apply(index.revision(), std::slice::from_ref(&edit))
        .ok()?;
    let parsed = fret_syntax::parse(candidate.text());
    if !parsed.is_ok() {
        return None;
    }
    let (owner, token) = token_at(parsed.root(), range)?;
    (token.kind() == K::String
        && (!declaration || matches!(owner.kind(), K::Import | K::Extern | K::Action)))
    .then_some(edit)
}

fn token_at(mut owner: SyntaxNode, range: TextRange) -> Option<(SyntaxNode, SyntaxToken)> {
    loop {
        let element = owner.children_with_tokens().find(|element| {
            let site = element.range();
            site.start <= range.start && range.end <= site.end
        })?;
        match element {
            SyntaxElement::Node(node) => owner = node,
            SyntaxElement::Token(token) => {
                return (token.range() == range).then_some((owner, token));
            }
        }
    }
}
