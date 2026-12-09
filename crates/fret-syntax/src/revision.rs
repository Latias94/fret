use crate::{Diagnostic, DiagnosticCode as D, ParseLimits, SyntaxKind as K, TextRange, lexer};
use lexer::LexToken;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Header {
    pub revision: TextRange,
    pub end: u32,
}

fn text(source: &str, token: LexToken) -> &str {
    &source[token.range.start as usize..token.range.end as usize]
}

fn is_header_name(source: &str, token: LexToken) -> bool {
    token.kind == K::Ident && text(source, token) == "fret"
}

fn read_header(source: &str, first: LexToken, rest: &[LexToken]) -> Result<Header, Diagnostic> {
    let mut tokens = rest.iter().copied();
    let invalid = |range| {
        Diagnostic::new(
            D::InvalidHeader,
            range,
            "expected contiguous @fret(N) on its own line",
        )
    };
    let mut previous = first;
    let mut revision = TextRange::default();
    for kind in [K::Ident, K::LParen, K::NumCandidate, K::RParen] {
        let token = tokens.next().ok_or_else(|| invalid(previous.range))?;
        if token.kind != kind || previous.range.end != token.range.start {
            return Err(invalid(token.range));
        }
        if kind == K::NumCandidate {
            let digits = text(source, token);
            if !digits.bytes().all(|byte| byte.is_ascii_digit())
                || digits.len() > 1 && digits.starts_with('0')
            {
                return Err(invalid(token.range));
            }
            revision = token.range;
        }
        previous = token;
    }
    let mut end = previous.range.end;
    for token in tokens {
        match token.kind {
            K::Newline | K::Eof => break,
            K::BlockComment if text(source, token).contains('\n') => break,
            K::Whitespace | K::LineComment | K::DocComment | K::BlockComment => {
                end = token.range.end;
            }
            _ => return Err(invalid(token.range)),
        }
    }
    Ok(Header { revision, end })
}

pub(crate) fn inspect(
    source: &str,
    lexed: &mut lexer::Lexed,
    limits: ParseLimits,
    module: bool,
) -> Option<Header> {
    let mut diagnostics = Vec::new();
    let mut header = None;
    let mut tokens = lexed
        .tokens
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, token)| !token.kind.is_trivia())
        .peekable();
    if module {
        let (index, first) = tokens.next().unwrap_or((
            lexed.tokens.len(),
            LexToken {
                kind: K::Eof,
                range: TextRange::new(source.len() as u32, source.len() as u32),
            },
        ));
        let result = if first.kind == K::At
            && tokens
                .peek()
                .is_some_and(|&(_, name)| is_header_name(source, name))
        {
            read_header(source, first, &lexed.tokens[index + 1..])
        } else {
            Err(Diagnostic::new(
                D::MissingHeader,
                first.range,
                "expected grammar revision header",
            ))
        };
        match result {
            Ok(detected) => {
                if &source[detected.revision.start as usize..detected.revision.end as usize] != "1"
                {
                    diagnostics.push(Diagnostic::new(
                        D::UnsupportedGrammarRevision,
                        detected.revision,
                        "unsupported grammar revision",
                    ));
                }
                header = Some(detected);
            }
            Err(diagnostic) => diagnostics.push(diagnostic),
        }
    }

    while diagnostics.len() < limits.max_errors.max(1) {
        let Some((_, token)) = tokens.next() else {
            break;
        };
        if token.kind == K::At
            && let Some(&(_, name)) = tokens.peek()
            && is_header_name(source, name)
        {
            diagnostics.push(Diagnostic::new(
                D::RepeatedHeader,
                TextRange::new(token.range.start, name.range.end),
                "revision header is only permitted as the first item",
            ));
        }
    }
    diagnostics.append(&mut lexed.diagnostics);
    diagnostics.truncate(limits.max_errors.max(1));
    lexed.diagnostics = diagnostics;
    header
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_excludes_bom_and_uses_the_first_nontrivia_line() {
        let source = "\u{feff}/* lead */\r\n\t@fret(1) /* tail */\r\nbody";
        let limits = ParseLimits::default();
        let mut lexed = lexer::lex_envelope(source, limits);
        let header = inspect(source, &mut lexed, limits, true).unwrap();
        assert!(lexed.diagnostics.is_empty());
        assert_eq!(
            &source[header.revision.start as usize..header.revision.end as usize],
            "1"
        );
        assert_eq!(&source[header.end as usize..], "\r\nbody");
    }

    #[test]
    fn repeated_header_detection_skips_only_the_initial_attempt() {
        let limits = ParseLimits::default();
        let cases: &[(&str, &[D])] = &[
            ("", &[D::MissingHeader]),
            ("@story()\n@fret(1)", &[D::MissingHeader, D::RepeatedHeader]),
            ("@ fret(1)", &[D::InvalidHeader]),
            ("@fret (1)", &[D::InvalidHeader]),
            ("@fret(01)", &[D::InvalidHeader]),
            ("@fret(1_0)", &[D::InvalidHeader]),
            ("@fret(1) body", &[D::InvalidHeader]),
            ("@fret(1) @fret(2)", &[D::InvalidHeader, D::RepeatedHeader]),
            ("@fret(1)\n@fret(1)", &[D::RepeatedHeader]),
        ];
        for &(source, expected) in cases {
            let mut lexed = lexer::lex_envelope(source, limits);
            inspect(source, &mut lexed, limits, true);
            let codes: Vec<_> = lexed.diagnostics.iter().map(|d| d.code).collect();
            assert_eq!(codes.as_slice(), expected, "{source:?}");
            if expected.contains(&D::RepeatedHeader) {
                let start = source.rfind("@fret").unwrap() as u32;
                assert_eq!(
                    lexed.diagnostics.last().unwrap().range,
                    TextRange::new(start, start + 5)
                );
            }
        }
    }

    #[test]
    fn unsupported_revision_keeps_unknown_unit_spelling() {
        let source = "@fret(27)\nfuture[100sec]";
        let limits = ParseLimits::default();
        let mut lexed = lexer::lex_envelope(source, limits);
        let header = inspect(source, &mut lexed, limits, true).unwrap();
        let [diagnostic] = lexed.diagnostics.as_slice() else {
            panic!("{:?}", lexed.diagnostics);
        };
        assert_eq!(diagnostic.code, D::UnsupportedGrammarRevision);
        assert_eq!(diagnostic.range, header.revision);
        assert_eq!(
            &source[header.revision.start as usize..header.revision.end as usize],
            "27"
        );
        assert!(
            lexed
                .tokens
                .iter()
                .any(|&token| { token.kind == K::NumCandidate && text(source, token) == "100sec" })
        );
    }
}
