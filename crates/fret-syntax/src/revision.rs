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

fn read_header(source: &str, tokens: &[LexToken]) -> Result<Header, Diagnostic> {
    let mut tokens = tokens
        .iter()
        .copied()
        .skip_while(|token| token.kind.is_trivia());
    let first = tokens.next().unwrap_or(LexToken {
        kind: K::Eof,
        range: TextRange::new(source.len() as u32, source.len() as u32),
    });
    if first.kind != K::At {
        return Err(Diagnostic::new(
            D::MissingHeader,
            first.range,
            "expected grammar revision header",
        ));
    }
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
        match kind {
            K::Ident if text(source, token) != "fret" => {
                return Err(Diagnostic::new(
                    D::MissingHeader,
                    token.range,
                    "expected grammar revision header",
                ));
            }
            K::NumCandidate => {
                let digits = text(source, token);
                if !digits.bytes().all(|byte| byte.is_ascii_digit())
                    || digits.len() > 1 && digits.starts_with('0')
                {
                    return Err(invalid(token.range));
                }
                revision = token.range;
            }
            _ => {}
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
    if module {
        match read_header(source, &lexed.tokens) {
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

    let mut tokens = lexed
        .tokens
        .iter()
        .copied()
        .filter(|token| {
            token.range.start >= header.map_or(0, |header| header.end) && !token.kind.is_trivia()
        })
        .peekable();
    while diagnostics.len() < limits.max_errors.max(1) {
        let Some(token) = tokens.next() else { break };
        if token.kind == K::At
            && let Some(name) = tokens.peek().copied()
            && name.kind == K::Ident
            && text(source, name) == "fret"
        {
            tokens.next();
            if !tokens
                .peek()
                .is_some_and(|next| next.kind == K::Minus && next.range.start == name.range.end)
            {
                diagnostics.push(Diagnostic::new(
                    D::RepeatedHeader,
                    TextRange::new(token.range.start, name.range.end),
                    "revision header is only permitted as the first item",
                ));
            }
        }
    }
    diagnostics.append(&mut lexed.diagnostics);
    diagnostics.truncate(limits.max_errors.max(1));
    lexed.diagnostics = diagnostics;
    header
}
