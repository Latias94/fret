use crate::{Diagnostic, DiagnosticCode as D, ParseLimits, SyntaxKind as K, TextRange};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LexToken {
    pub kind: K,
    pub range: TextRange,
}
/// A restart point in normal mode, outside any format token tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LexerCheckpoint {
    pub offset: u32,
    pub token_index: usize,
}
#[derive(Debug)]
pub struct Lexed {
    pub tokens: Vec<LexToken>,
    pub diagnostics: Vec<Diagnostic>,
    pub checkpoints: Vec<LexerCheckpoint>,
    /// Start of the unprocessed suffix, represented by a single error token.
    pub truncation: Option<u32>,
    pub(crate) delimiter_depth: usize,
}

pub fn lex(source: &str, limits: ParseLimits) -> Lexed {
    lex_entry(source, limits, false)
}

pub(crate) fn lex_interpolation(source: &str, limits: ParseLimits) -> Lexed {
    lex_entry(source, limits, true)
}

fn lex_entry(source: &str, limits: ParseLimits, interpolation: bool) -> Lexed {
    let mut lexer = Lexer {
        source,
        pos: 0,
        tokens: Vec::new(),
        diagnostics: Vec::new(),
        checkpoints: Vec::new(),
        limits,
        truncation: None,
        delimiters: Vec::new(),
        delimiter_depth: 0,
    };
    if !limits.accepts_bytes(source.len()) {
        lexer.error(D::ByteLimitExceeded, 0, 0, "source byte limit exceeded");
        if source.len() <= u32::MAX as usize {
            lexer.stop(None);
        }
    } else {
        if interpolation {
            while lexer.trivia().is_some() {}
            let braced = lexer.tail().starts_with('{');
            if braced {
                lexer.emit(K::InterpOpen, lexer.pos + 1);
            }
            lexer.interpolation(0, braced);
        }
        while lexer.can_scan() {
            if lexer.checkpoints.len() == limits.checkpoint_budget() {
                lexer.stop(Some((
                    D::TokenLimitExceeded,
                    "lexer checkpoint limit exceeded",
                )));
                break;
            }
            if !interpolation {
                lexer.checkpoints.push(LexerCheckpoint {
                    offset: lexer.pos as u32,
                    token_index: lexer.tokens.len(),
                });
            }
            lexer.normal(0);
        }
    }
    if !interpolation && lexer.diagnostics.is_empty() {
        lexer.checkpoints.push(LexerCheckpoint {
            offset: lexer.pos as u32,
            token_index: lexer.tokens.len(),
        });
    }
    lexer.emit(K::Eof, lexer.pos);
    Lexed {
        tokens: lexer.tokens,
        diagnostics: lexer.diagnostics,
        checkpoints: lexer.checkpoints,
        truncation: lexer.truncation,
        delimiter_depth: lexer.delimiter_depth,
    }
}
struct Lexer<'a> {
    source: &'a str,
    pos: usize,
    tokens: Vec<LexToken>,
    diagnostics: Vec<Diagnostic>,
    checkpoints: Vec<LexerCheckpoint>,
    limits: ParseLimits,
    truncation: Option<u32>,
    delimiters: Vec<K>,
    delimiter_depth: usize,
}
fn bidi(c: char) -> bool {
    matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}
fn run_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'%')
}
/// Byte length of a decimal number prefix, including a complete exponent.
pub(crate) fn number_prefix(s: &str) -> usize {
    let b = s.as_bytes();
    let mut i = 0;
    while b.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    if i == 0 {
        return 0;
    }
    if b.get(i) == Some(&b'.') && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
        i += 1;
        while b.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(b.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        let first = j;
        while b.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
        }
        if j > first {
            i = j;
        }
    }
    i
}
impl Lexer<'_> {
    fn tail(&self) -> &str {
        &self.source[self.pos..]
    }
    fn emit(&mut self, kind: K, end: usize) -> K {
        if kind != K::Eof {
            if self.truncation.is_some() {
                return K::Eof;
            }
            if self.tokens.len() >= self.limits.token_budget() {
                self.stop(Some((D::TokenLimitExceeded, "lexer token limit exceeded")));
                return K::Eof;
            }
            if let Some(close) = kind.closer() {
                if self.delimiters.len() >= self.limits.depth() {
                    self.stop(Some((
                        D::DepthLimitExceeded,
                        "lexer delimiter depth limit exceeded",
                    )));
                    return K::Eof;
                }
                self.delimiters.push(close);
                self.delimiter_depth = self.delimiter_depth.max(self.delimiters.len());
            } else if kind.is_closer() {
                if let Some(index) = self.delimiters.iter().rposition(|&close| close == kind) {
                    self.delimiters.truncate(index);
                } else {
                    self.delimiters.clear();
                }
            }
        }
        self.tokens.push(LexToken {
            kind,
            range: TextRange::new(self.pos as u32, end as u32),
        });
        self.pos = end;
        kind
    }
    fn stop(&mut self, diagnostic: Option<(D, &str)>) {
        if self.truncation.is_some() {
            return;
        }
        if let Some((code, message)) = diagnostic {
            self.error(code, self.pos, self.pos, message);
        } else if self.diagnostics.len() >= self.limits.max_errors.max(1) {
            let mut first_error = None;
            for (index, token) in self.tokens.iter().enumerate().rev() {
                if token.kind == K::ErrorToken {
                    first_error = Some((index, token.range.start as usize));
                } else if !token.kind.is_trivia() {
                    break;
                }
            }
            if let Some((index, offset)) = first_error {
                self.pos = offset;
                self.tokens.truncate(index);
            }
        }
        self.truncation = Some(self.pos as u32);
        self.checkpoints
            .retain(|point| point.offset < self.pos as u32);
        if self.pos < self.source.len() {
            self.tokens.push(LexToken {
                kind: K::ErrorToken,
                range: TextRange::new(self.pos as u32, self.source.len() as u32),
            });
            self.pos = self.source.len();
        }
    }
    fn can_scan(&mut self) -> bool {
        if self.truncation.is_none() && self.diagnostics.len() >= self.limits.max_errors.max(1) {
            self.stop(None);
        }
        self.pos < self.source.len() && self.truncation.is_none()
    }
    fn error(&mut self, code: D, start: usize, end: usize, msg: &str) {
        if self.diagnostics.len() < self.limits.max_errors.max(1) {
            self.diagnostics.push(Diagnostic::new(
                code,
                TextRange::new(start as u32, end as u32),
                msg,
            ));
        }
    }
    fn trivia(&mut self) -> Option<K> {
        if !self.can_scan() {
            return None;
        }
        let s = self.tail();
        let start = self.pos;
        let b = *s.as_bytes().first()?;
        let (kind, end) = match b {
            b' ' | b'\t' => (
                K::Whitespace,
                start + s.bytes().take_while(|b| matches!(b, b' ' | b'\t')).count(),
            ),
            b'\n' => (K::Newline, start + 1),
            b'\r' if s.starts_with("\r\n") => (K::Newline, start + 2),
            b'\r' => {
                self.error(
                    D::BareCarriageReturn,
                    start,
                    start + 1,
                    "bare carriage return",
                );
                (K::BareCr, start + 1)
            }
            b'/' if s.starts_with("//") => {
                let end = start + s.find(['\r', '\n']).unwrap_or(s.len());
                let kind = if s.starts_with("///") {
                    K::DocComment
                } else {
                    K::LineComment
                };
                (kind, end)
            }
            b'/' if s.starts_with("/*") => {
                let bytes = self.source.as_bytes();
                let mut i = start + 2;
                let mut depth = 1;
                while i < bytes.len() && depth > 0 {
                    match bytes.get(i..i + 2) {
                        Some(b"/*") => {
                            depth += 1;
                            i += 2;
                        }
                        Some(b"*/") => {
                            depth -= 1;
                            i += 2;
                        }
                        _ => {
                            i += 1;
                        }
                    }
                }
                if depth > 0 {
                    self.error(
                        D::UnterminatedComment,
                        start,
                        i,
                        "unterminated block comment",
                    );
                }
                (K::BlockComment, i)
            }
            _ => return None,
        };
        if matches!(kind, K::LineComment | K::DocComment | K::BlockComment) {
            for (i, c) in self.source[start..end].char_indices() {
                let p = start + i;
                if c == '\r' && self.source.as_bytes().get(p + 1) != Some(&b'\n') {
                    self.error(D::BareCarriageReturn, p, p + 1, "bare carriage return");
                }
                if bidi(c) {
                    self.error(
                        D::BidiControlCharacter,
                        p,
                        p + c.len_utf8(),
                        "unescaped bidi control",
                    );
                }
            }
        }
        Some(self.emit(kind, end))
    }
    fn escape(&mut self, start: usize) -> usize {
        let s = &self.source[start + 1..];
        if let Some(c) = s.chars().next() {
            if matches!(c, '"' | '\\' | 'n' | 'r' | 't') {
                return start + 2;
            }
            if let Some(rest) = s.strip_prefix("u{") {
                let n = rest.bytes().take_while(u8::is_ascii_hexdigit).count();
                if n > 0 && rest.as_bytes().get(n) == Some(&b'}') {
                    let end = start + 4 + n;
                    if u32::from_str_radix(rest[..n].trim_start_matches('0'), 16)
                        .ok()
                        .or_else(|| rest[..n].bytes().all(|b| b == b'0').then_some(0))
                        .and_then(char::from_u32)
                        .is_some()
                    {
                        return end;
                    }
                    self.error(D::InvalidEscape, start, end, "invalid Unicode scalar");
                    return end;
                }
            }
            if !matches!(c, '\r' | '\n') {
                self.error(
                    D::InvalidEscape,
                    start,
                    start + 1 + c.len_utf8(),
                    "invalid escape",
                );
                return start + 1 + c.len_utf8();
            }
        }
        self.error(D::InvalidEscape, start, start + 1, "incomplete escape");
        start + 1
    }
    fn normal(&mut self, depth: usize) -> K {
        if let Some(k) = self.trivia() {
            return k;
        }
        let start = self.pos;
        let s = self.tail();
        let b = s.as_bytes()[0];
        if s.starts_with("f\"") {
            if depth >= self.limits.depth() {
                self.stop(Some((D::DepthLimitExceeded, "format depth limit exceeded")));
                return K::Eof;
            }
            if self.emit(K::FmtOpen, start + 2) == K::FmtOpen {
                self.format(depth + 1);
            }
            return if self.truncation.is_some() {
                K::Eof
            } else {
                K::FmtOpen
            };
        }
        if b == b'r' {
            let hashes = s.as_bytes()[1..].iter().take_while(|&&b| b == b'#').count();
            if hashes <= 16 && s.as_bytes().get(hashes + 1) == Some(&b'"') {
                let open = hashes + 2;
                let close = format!("\"{}", "#".repeat(hashes));
                if let Some(i) = s[open..].find(&close) {
                    return self.emit(K::Raw, start + open + i + close.len());
                }
                self.error(
                    D::UnterminatedString,
                    start,
                    self.source.len(),
                    "unterminated raw string",
                );
                return self.emit(K::ErrorToken, self.source.len());
            }
        }
        if b == b'"' {
            let mut i = start + 1;
            while i < self.source.len() {
                let c = self.source[i..].chars().next().unwrap();
                match c {
                    '"' => return self.emit(K::String, i + 1),
                    '\r' | '\n' => break,
                    '\\' => i = self.escape(i),
                    _ => {
                        if bidi(c) {
                            self.error(
                                D::BidiControlCharacter,
                                i,
                                i + c.len_utf8(),
                                "unescaped bidi control",
                            );
                        }
                        i += c.len_utf8();
                    }
                }
            }
            self.error(D::UnterminatedString, start, i, "unterminated string");
            return self.emit(K::ErrorToken, i);
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let n = s
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                .count();
            return self.emit(K::Ident, start + n);
        }
        if b.is_ascii_digit() {
            let mut n = s.bytes().take_while(|&b| run_byte(b)).count();
            if matches!(s.as_bytes().get(n), Some(b'+' | b'-'))
                && matches!(s.as_bytes().get(n - 1), Some(b'e' | b'E'))
                && number_prefix(&s[..n - 1]) == n - 1
            {
                n += 1;
                n += s[n..].bytes().take_while(|&b| run_byte(b)).count();
            }
            return self.emit(K::NumCandidate, start + n);
        }
        if b == b'#' {
            let n = 1 + s[1..]
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                .count();
            let valid =
                matches!(n - 1, 3 | 4 | 6 | 8) && s[1..n].bytes().all(|b| b.is_ascii_hexdigit());
            if !valid {
                self.error(D::InvalidColor, start, start + n, "invalid color candidate");
            }
            return self.emit(if valid { K::Color } else { K::ErrorToken }, start + n);
        }
        for (spelling, kind) in PUNCT {
            if s.starts_with(spelling) {
                return self.emit(*kind, start + spelling.len());
            }
        }
        let c = s.chars().next().unwrap();
        self.error(
            if bidi(c) {
                D::BidiControlCharacter
            } else {
                D::UnexpectedToken
            },
            start,
            start + c.len_utf8(),
            "unexpected character",
        );
        self.emit(K::ErrorToken, start + c.len_utf8())
    }
    fn format(&mut self, depth: usize) {
        while self.can_scan() {
            let start = self.pos;
            let s = self.tail();
            let c = s.chars().next().unwrap();
            match c {
                '"' => {
                    self.emit(K::FmtClose, start + 1);
                    return;
                }
                '{' | '}' if s.starts_with("{{") || s.starts_with("}}") => {
                    self.emit(K::FmtEscape, start + 2);
                }
                '{' => {
                    self.emit(K::InterpOpen, start + 1);
                    self.interpolation(depth, true);
                }
                '\\' => {
                    let end = self.escape(start);
                    self.emit(K::FmtEscape, end);
                }
                '\r' | '\n' => break,
                '}' => {
                    self.error(
                        D::UnexpectedToken,
                        start,
                        start + 1,
                        "unescaped format brace",
                    );
                    self.emit(K::ErrorToken, start + 1);
                }
                _ if bidi(c) => {
                    self.error(
                        D::BidiControlCharacter,
                        start,
                        start + c.len_utf8(),
                        "unescaped bidi control",
                    );
                    self.emit(K::ErrorToken, start + c.len_utf8());
                }
                _ => {
                    let n = s
                        .char_indices()
                        .find(|&(_, c)| {
                            matches!(c, '"' | '{' | '}' | '\\' | '\r' | '\n') || bidi(c)
                        })
                        .map_or(s.len(), |(i, _)| i);
                    self.emit(K::FmtText, start + n);
                }
            }
        }
        if self.truncation.is_none() {
            self.error(
                D::UnterminatedString,
                self.pos,
                self.pos,
                "unterminated format string",
            );
        }
    }
    fn interpolation(&mut self, depth: usize, braced: bool) {
        let mut closers = Vec::new();
        let mut pending = 0usize;
        while self.can_scan() {
            let s = self.tail();
            let start = self.pos;
            if braced && closers.is_empty() && s.starts_with('}') {
                self.emit(K::InterpClose, start + 1);
                return;
            }
            if closers.is_empty() && pending == 0 && s.starts_with(':') && !s.starts_with("::") {
                self.emit(K::FmtColon, start + 1);
                while self.trivia().is_some() {}
                let start = self.pos;
                let s = self.tail();
                let n = s
                    .char_indices()
                    .find(|&(i, c)| {
                        matches!(c, ' ' | '\t' | '\r' | '\n' | '}')
                            || s[i..].starts_with("//")
                            || s[i..].starts_with("/*")
                    })
                    .map_or(s.len(), |(i, _)| i);
                let mut escaped = false;
                for (offset, ch) in self.source[start..start + n].char_indices() {
                    if bidi(ch) && !escaped {
                        self.error(
                            D::BidiControlCharacter,
                            start + offset,
                            start + offset + ch.len_utf8(),
                            "unescaped bidi control",
                        );
                    }
                    escaped = ch == '\\' && !escaped;
                }
                self.emit(K::FmtPrecision, self.pos + n);
                while self.trivia().is_some() {}
                if braced && self.tail().starts_with('}') {
                    self.emit(K::InterpClose, self.pos + 1);
                    return;
                }
                if braced && self.truncation.is_none() {
                    self.error(
                        D::InvalidPrecision,
                        self.pos,
                        self.pos,
                        "expected interpolation close",
                    );
                }
                return;
            }
            let k = self.normal(depth);
            if let Some(close) = k.closer().filter(|_| k != K::FmtOpen) {
                if closers.len() >= self.limits.depth() {
                    self.stop(Some((
                        D::DepthLimitExceeded,
                        "interpolation delimiter depth limit exceeded",
                    )));
                    return;
                }
                closers.push(close);
            } else if matches!(k, K::RParen | K::RBracket | K::RBrace) {
                if closers.pop() != Some(k) {
                    self.error(
                        D::UnexpectedToken,
                        start,
                        self.pos,
                        "unbalanced interpolation",
                    );
                }
            } else if closers.is_empty() {
                if k == K::Question {
                    pending += 1;
                } else if k == K::Colon {
                    pending = pending.saturating_sub(1);
                }
            }
        }
        if braced && self.truncation.is_none() {
            self.error(
                D::UnterminatedString,
                self.pos,
                self.pos,
                "unterminated interpolation",
            );
        }
    }
}
const PUNCT: &[(&str, K)] = &[
    ("<=>", K::Bind),
    ("=>", K::Arrow),
    ("::", K::ColonColon),
    ("...", K::Ellipsis),
    ("$(", K::QueryOpen),
    ("??", K::Coalesce),
    ("||", K::Or),
    ("&&", K::And),
    ("==", K::EqEq),
    ("!=", K::NotEq),
    ("<=", K::Le),
    (">=", K::Ge),
    ("(", K::LParen),
    (")", K::RParen),
    ("[", K::LBracket),
    ("]", K::RBracket),
    ("{", K::LBrace),
    ("}", K::RBrace),
    (",", K::Comma),
    (";", K::Semicolon),
    (".", K::Dot),
    ("@", K::At),
    ("&", K::Amp),
    (":", K::Colon),
    ("=", K::Eq),
    ("?", K::Question),
    ("<", K::Lt),
    (">", K::Gt),
    ("!", K::Bang),
    ("+", K::Plus),
    ("-", K::Minus),
    ("*", K::Star),
    ("/", K::Slash),
    ("%", K::Percent),
];
