use crate::string_literal::{raw_closing_quote, split_raw_open};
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

/// Tokenize source with revision-one numeric spelling rules.
pub fn lex(source: &str, limits: ParseLimits) -> Lexed {
    let mut lexed = lex_envelope(source, limits);
    validate_numbers(source, &mut lexed, limits);
    lexed
}

/// Scan the shared token envelope before selecting a grammar revision.
pub(crate) fn lex_envelope(source: &str, limits: ParseLimits) -> Lexed {
    lex_entry(source, limits, false)
}

/// Diagnose revision-one number spellings while preserving token boundaries.
pub(crate) fn validate_numbers(source: &str, lexed: &mut Lexed, limits: ParseLimits) {
    let budget = limits.max_errors.max(1);
    for token in &lexed.tokens {
        if lexed.diagnostics.len() >= budget {
            break;
        }
        if token.kind == K::NumCandidate
            && number_kind(&source[token.range.start as usize..token.range.end as usize]).is_none()
        {
            lexed.diagnostics.push(Diagnostic::new(
                D::InvalidNumberSuffix,
                token.range,
                "invalid numeric spelling or unit suffix",
            ));
        }
    }
}

pub(crate) fn lex_interpolation(source: &str, limits: ParseLimits) -> Lexed {
    let mut lexed = lex_entry(source, limits, true);
    validate_numbers(source, &mut lexed, limits);
    lexed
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
pub(crate) fn forbidden_control(c: char) -> Option<(D, &'static str)> {
    Some(match c {
        '\u{061c}'
        | '\u{200e}'..='\u{200f}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2066}'..='\u{2069}' => (D::BidiControlCharacter, "unescaped bidi control"),
        '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}' => {
            (D::ZeroWidthControlCharacter, "unescaped zero-width control")
        }
        '\t' | '\n' => return None,
        '\r' => (D::BareCarriageReturn, "bare carriage return"),
        '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' => {
            (D::ControlCharacter, "unescaped control character")
        }
        _ => return None,
    })
}
fn word_len(text: &str) -> usize {
    text.bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        .count()
}

fn starts_line_break(text: &str) -> bool {
    text.starts_with('\n') || text.starts_with("\r\n")
}

fn digit_run(bytes: &[u8], mut i: usize) -> usize {
    while bytes.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
        if bytes.get(i) == Some(&b'_') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    i
}

fn number_prefix(s: &str) -> usize {
    let b = s.as_bytes();
    let i = digit_run(b, 0);
    if i > 0 && b.get(i) == Some(&b'.') && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
        return digit_run(b, i + 1);
    }
    i
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NumberKind {
    Uint,
    Number,
    Unit,
}

pub(crate) fn number_kind(candidate: &str) -> Option<NumberKind> {
    let prefix = number_prefix(candidate);
    if prefix == 0 {
        return None;
    }
    let (magnitude, suffix) = candidate.split_at(prefix);
    let uint = !magnitude.contains('.');
    Some(match suffix {
        "" if uint => NumberKind::Uint,
        "" => NumberKind::Number,
        "%" | "px" | "dp" | "rem" | "vw" | "vh" | "vmin" | "vmax" | "fr" | "x" | "ms" | "s"
        | "deg" | "rad" | "turn" => NumberKind::Unit,
        "u64" if uint && uint_value(magnitude).is_some() => NumberKind::Unit,
        _ => return None,
    })
}

pub(crate) fn uint_value(text: &str) -> Option<u64> {
    if text.is_empty() || digit_run(text.as_bytes(), 0) != text.len() {
        return None;
    }
    text.bytes()
        .filter(|&byte| byte != b'_')
        .try_fold(0u64, |value, byte| {
            value.checked_mul(10)?.checked_add(u64::from(byte - b'0'))
        })
}

fn numeric_candidate_len(s: &str) -> usize {
    let prefix = number_prefix(s);
    let suffix = &s[prefix..];
    if suffix.starts_with('%') {
        prefix + 1
    } else {
        prefix + word_len(suffix)
    }
}

fn block_comment_end(source: &str, start: usize) -> (usize, usize, usize) {
    let bytes = source.as_bytes();
    let mut offset = start + 2;
    let mut depth = 1usize;
    let mut maximum = depth;
    while offset < bytes.len() && depth > 0 {
        match bytes.get(offset..offset + 2) {
            Some(b"/*") => {
                depth += 1;
                maximum = maximum.max(depth);
                offset += 2;
            }
            Some(b"*/") => {
                depth -= 1;
                offset += 2;
            }
            _ => offset += 1,
        }
    }
    (offset, depth, maximum)
}

fn valid_precision(text: &str) -> bool {
    text.strip_prefix('.').is_some_and(|digits| {
        !digits.is_empty()
            && digits.len() <= 2
            && digits.bytes().all(|byte| byte.is_ascii_digit())
            && digits.parse::<u8>().is_ok_and(|value| value <= 18)
    })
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
    fn check_controls(&mut self, start: usize, end: usize) {
        for (offset, ch) in self.source[start..end].char_indices() {
            let position = start + offset;
            if ch == '\r' && self.source.as_bytes().get(position + 1) == Some(&b'\n') {
                continue;
            }
            if let Some((code, message)) = forbidden_control(ch) {
                self.error(code, position, position + ch.len_utf8(), message);
            }
        }
    }
    fn trivia(&mut self) -> Option<K> {
        if !self.can_scan() {
            return None;
        }
        let s = self.tail();
        let start = self.pos;
        if start == 0 && s.starts_with('\u{feff}') {
            return Some(self.emit(K::Bom, 3));
        }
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
                let (end, depth, maximum) = block_comment_end(self.source, start);
                if maximum > self.limits.depth() {
                    self.error(
                        D::DepthLimitExceeded,
                        start,
                        end,
                        "comment depth limit exceeded",
                    );
                }
                if depth > 0 {
                    self.error(
                        D::UnterminatedComment,
                        start,
                        end,
                        "unterminated block comment",
                    );
                }
                (K::BlockComment, end)
            }
            _ => return None,
        };
        if matches!(kind, K::LineComment | K::DocComment | K::BlockComment) {
            self.check_controls(start, end);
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
                    if n <= 6
                        && u32::from_str_radix(&rest[..n], 16)
                            .ok()
                            .and_then(char::from_u32)
                            .is_some()
                    {
                        return end;
                    }
                    self.error(D::InvalidEscape, start, end, "invalid Unicode scalar");
                    return end;
                }
            }
            if !starts_line_break(s) {
                let end = start + 1 + c.len_utf8();
                if let Some((code, message)) = forbidden_control(c) {
                    self.error(code, start + 1, end, message);
                } else {
                    self.error(D::InvalidEscape, start, end, "invalid escape");
                }
                return end;
            }
        }
        self.error(D::InvalidEscape, start, start + 1, "incomplete escape");
        start + 1
    }
    fn cooked_string(&mut self, start: usize) -> K {
        let mut end = start + 1;
        while let Some(c) = self.source[end..].chars().next() {
            if starts_line_break(&self.source[end..]) {
                break;
            }
            match c {
                '"' => return self.emit(K::String, end + 1),
                '\\' => end = self.escape(end),
                _ => {
                    let next = end + c.len_utf8();
                    if let Some((code, message)) = forbidden_control(c) {
                        self.error(code, end, next, message);
                    }
                    end = next;
                }
            }
        }
        self.error(D::UnterminatedString, start, end, "unterminated string");
        self.emit(K::ErrorToken, end)
    }
    fn normal(&mut self, depth: usize) -> K {
        if !self.can_scan() {
            return K::Eof;
        }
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
        if let Some((marks, body)) = split_raw_open(s) {
            let body_start = start + marks.len() + 2;
            if let Some(quote) = raw_closing_quote(body, marks) {
                let body_end = body_start + quote;
                let end = body_end + 1 + marks.len();
                self.check_controls(body_start, body_end);
                return self.emit(K::Raw, end);
            }
            let end = self.source.len();
            self.check_controls(body_start, end);
            self.error(D::UnterminatedString, start, end, "unterminated raw string");
            return self.emit(K::ErrorToken, end);
        }
        if b == b'"' {
            return self.cooked_string(start);
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            return self.emit(K::Ident, start + word_len(s));
        }
        if b.is_ascii_digit() {
            return self.emit(K::NumCandidate, start + numeric_candidate_len(s));
        }
        if b == b'#' {
            let n = 1 + word_len(&s[1..]);
            let valid = matches!(n - 1, 3 | 4 | 6 | 8)
                && s.as_bytes()[1..n].iter().all(u8::is_ascii_hexdigit);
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
        let (code, message) =
            forbidden_control(c).unwrap_or((D::UnexpectedToken, "unexpected character"));
        self.error(code, start, start + c.len_utf8(), message);
        self.emit(K::ErrorToken, start + c.len_utf8())
    }
    fn format(&mut self, depth: usize) {
        while self.can_scan() {
            let start = self.pos;
            let s = self.tail();
            if starts_line_break(s) {
                break;
            }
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
                '}' => {
                    self.error(
                        D::UnexpectedToken,
                        start,
                        start + 1,
                        "unescaped format brace",
                    );
                    self.emit(K::ErrorToken, start + 1);
                }
                _ if forbidden_control(c).is_some() => {
                    let end = start + c.len_utf8();
                    self.check_controls(start, end);
                    self.emit(K::ErrorToken, end);
                }
                _ => {
                    let n = s
                        .char_indices()
                        .find(|&(_, c)| {
                            matches!(c, '"' | '{' | '}' | '\\' | '\n')
                                || forbidden_control(c).is_some()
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
        let mut type_depth = 0usize;
        let mut previous = K::InterpOpen;
        let mut pending = 0usize;
        let mut precision = false;
        while self.can_scan() {
            if self.trivia().is_some() {
                continue;
            }
            if !self.can_scan() {
                break;
            }
            let s = self.tail();
            let start = self.pos;
            if braced && closers.is_empty() && s.starts_with('}') {
                self.emit(K::InterpClose, start + 1);
                return;
            }
            if !precision
                && closers.is_empty()
                && type_depth == 0
                && pending == 0
                && s.starts_with(':')
                && !matches!(s.as_bytes().get(1), Some(b':' | b'='))
            {
                self.emit(K::FmtColon, start + 1);
                precision = true;
                self.precision(braced);
                continue;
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
                // Only a turbofish opens an angle-delimited type list here.
                match k {
                    K::Lt if previous == K::ColonColon || type_depth > 0 => type_depth += 1,
                    K::Gt | K::Ge => type_depth = type_depth.saturating_sub(1),
                    K::GtGt | K::GtGtEq => type_depth = type_depth.saturating_sub(2),
                    K::Question if type_depth == 0 => pending += 1,
                    K::Colon if type_depth == 0 => pending = pending.saturating_sub(1),
                    _ => {}
                }
            }
            previous = k;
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

    fn precision(&mut self, braced: bool) {
        let after_colon = self.pos;
        while self.trivia().is_some() {}
        if self.truncation.is_some() {
            return;
        }
        let start = self.pos;
        if start != after_colon {
            self.error(
                D::InvalidPrecision,
                after_colon,
                start,
                "precision must immediately follow ':'",
            );
        }
        let width = self
            .tail()
            .strip_prefix('.')
            .filter(|digits| digits.as_bytes().first().is_some_and(u8::is_ascii_digit))
            .map_or(0, |digits| {
                1 + digits.bytes().take_while(u8::is_ascii_digit).count()
            });
        let end = start + width;
        if !valid_precision(&self.source[start..end]) {
            self.error(
                D::InvalidPrecision,
                start,
                end,
                "expected precision 0 through 18",
            );
        }
        if width == 0 {
            return;
        }
        self.emit(K::FmtPrecision, end);
        while self.trivia().is_some() {}
        if self.truncation.is_none()
            && ((braced && !self.tail().starts_with('}')) || (!braced && !self.tail().is_empty()))
        {
            let end = self.pos + self.tail().chars().next().map_or(0, char::len_utf8);
            self.error(
                D::InvalidPrecision,
                self.pos,
                end,
                "expected end of interpolation precision",
            );
        }
    }
}
const PUNCT: &[(&str, K)] = &[
    ("<=>?", K::BindForward),
    ("<=>", K::Bind),
    ("=>", K::Arrow),
    ("->", K::ThinArrow),
    ("::", K::ColonColon),
    (":=", K::ColonEq),
    ("...", K::Ellipsis),
    ("..", K::DotDot),
    ("?.", K::QuestionDot),
    ("??", K::Coalesce),
    ("||", K::Or),
    ("|", K::Pipe),
    ("&&", K::And),
    ("==", K::EqEq),
    ("!=", K::NotEq),
    ("<=", K::Le),
    (">>=", K::GtGtEq),
    (">>", K::GtGt),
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
    ("$", K::Dollar),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn significant_tokens<'a>(text: &'a str, lexed: &Lexed) -> Vec<(K, &'a str)> {
        lexed
            .tokens
            .iter()
            .filter(|token| !token.kind.is_trivia() && token.kind != K::Eof)
            .map(|token| {
                (
                    token.kind,
                    &text[token.range.start as usize..token.range.end as usize],
                )
            })
            .collect()
    }

    #[test]
    fn numeric_candidates_use_the_closed_unit_set() {
        for suffix in [
            "%", "px", "dp", "rem", "vw", "vh", "vmin", "vmax", "fr", "x", "ms", "s", "deg", "rad",
            "turn", "u64",
        ] {
            let text = format!("1_000{suffix}");
            let lexed = lex(&text, ParseLimits::default());
            assert!(lexed.diagnostics.is_empty(), "{text}");
            assert_eq!(
                significant_tokens(&text, &lexed),
                [(K::NumCandidate, text.as_str())]
            );
            assert_eq!(number_kind(&text), Some(NumberKind::Unit));
        }
        for (text, expected) in [
            ("0", Some(NumberKind::Uint)),
            ("0001", Some(NumberKind::Uint)),
            ("99999999999999999999999", Some(NumberKind::Uint)),
            ("0.000_5", Some(NumberKind::Number)),
            ("18_446_744_073_709_551_615u64", Some(NumberKind::Unit)),
            ("1e5", None),
            ("1.0u64", None),
            ("18_446_744_073_709_551_616u64", None),
            ("100_px", None),
            ("1__0", None),
            ("1_", None),
        ] {
            let lexed = lex(text, ParseLimits::default());
            assert_eq!(significant_tokens(text, &lexed), [(K::NumCandidate, text)]);
            assert_eq!(number_kind(text), expected, "{text}");
            if expected.is_none() {
                let [diagnostic] = lexed.diagnostics.as_slice() else {
                    panic!("{text}: {:?}", lexed.diagnostics);
                };
                assert_eq!(diagnostic.code, D::InvalidNumberSuffix);
                assert_eq!(diagnostic.range, TextRange::new(0, text.len() as u32));
            } else {
                assert!(lexed.diagnostics.is_empty(), "{text}");
            }
        }
    }

    #[test]
    fn number_validation_keeps_envelope_tokens_and_checkpoints() {
        let text = "deep.0.10.name 0. 100sec 1_0.2_5e-1_0px 50%2";
        let limits = ParseLimits::default();
        let lexed = lex(text, limits);
        let envelope = lex_envelope(text, limits);
        assert!(envelope.diagnostics.is_empty());
        assert_eq!(envelope.tokens, lexed.tokens);
        assert_eq!(envelope.checkpoints, lexed.checkpoints);
        assert_eq!(
            significant_tokens(text, &lexed),
            [
                (K::Ident, "deep"),
                (K::Dot, "."),
                (K::NumCandidate, "0.10"),
                (K::Dot, "."),
                (K::Ident, "name"),
                (K::NumCandidate, "0"),
                (K::Dot, "."),
                (K::NumCandidate, "100sec"),
                (K::NumCandidate, "1_0.2_5e"),
                (K::Minus, "-"),
                (K::NumCandidate, "1_0px"),
                (K::NumCandidate, "50%"),
                (K::NumCandidate, "2"),
            ]
        );
        let diagnostics: Vec<_> = lexed
            .diagnostics
            .iter()
            .map(|d| (d.code, &text[d.range.start as usize..d.range.end as usize]))
            .collect();
        assert_eq!(
            diagnostics,
            [
                (D::InvalidNumberSuffix, "100sec"),
                (D::InvalidNumberSuffix, "1_0.2_5e"),
            ]
        );
    }

    #[test]
    fn punctuation_and_colors_use_whole_candidates() {
        let text =
            "$view?.size := ... .. . >>= >> >= <=>? <=> #aBc #1234 #abcdef #abcdef00 #ff00gg_";
        let lexed = lex(text, ParseLimits::default());
        assert_eq!(
            significant_tokens(text, &lexed),
            [
                (K::Dollar, "$"),
                (K::Ident, "view"),
                (K::QuestionDot, "?."),
                (K::Ident, "size"),
                (K::ColonEq, ":="),
                (K::Ellipsis, "..."),
                (K::DotDot, ".."),
                (K::Dot, "."),
                (K::GtGtEq, ">>="),
                (K::GtGt, ">>"),
                (K::Ge, ">="),
                (K::BindForward, "<=>?"),
                (K::Bind, "<=>"),
                (K::Color, "#aBc"),
                (K::Color, "#1234"),
                (K::Color, "#abcdef"),
                (K::Color, "#abcdef00"),
                (K::ErrorToken, "#ff00gg_"),
            ]
        );
        let [diagnostic] = lexed.diagnostics.as_slice() else {
            panic!("{:?}", lexed.diagnostics);
        };
        assert_eq!(diagnostic.code, D::InvalidColor);
        assert_eq!(
            &text[diagnostic.range.start as usize..diagnostic.range.end as usize],
            "#ff00gg_"
        );
    }

    #[test]
    fn physical_whitespace_and_nested_comments_stay_lossless() {
        let text = "\u{feff}\t/// note\r\n/* outer /*\tinner */\n*/\"a\t\" f\"b\t{r#\"c\r\nd\"#}\"";
        let lexed = lex(text, ParseLimits::default());
        assert!(lexed.diagnostics.is_empty(), "{:?}", lexed.diagnostics);
        assert_eq!(lexed.tokens[0].kind, K::Bom);
        assert_eq!(lexed.tokens[0].range, TextRange::new(0, 3));
        assert_eq!(lexed.tokens[2].kind, K::DocComment);
        assert_eq!(lexed.tokens[3].kind, K::Newline);
        assert_eq!(lexed.tokens[3].range.len(), 2);
        assert_eq!(lexed.tokens[4].kind, K::BlockComment);

        let text = "/* outer /* inner */";
        let lexed = lex(text, ParseLimits::default());
        assert_eq!(lexed.tokens[0].kind, K::BlockComment);
        assert_eq!(lexed.diagnostics[0].code, D::UnterminatedComment);
        assert_eq!(
            lexed.diagnostics[0].range,
            TextRange::new(0, text.len() as u32)
        );
    }

    #[test]
    fn unescaped_controls_report_the_offending_bytes_in_each_mode() {
        for (ch, code) in [
            ('\u{202e}', D::BidiControlCharacter),
            ('\u{feff}', D::ZeroWidthControlCharacter),
            ('\u{0085}', D::ControlCharacter),
            ('\r', D::BareCarriageReturn),
        ] {
            for (prefix, suffix) in [
                ("\u{feff}", ""),
                ("// é", "\r\n"),
                ("/* é", "*/"),
                ("r#\"é", "\"#"),
                ("\"é", "\""),
                ("\"é\\", "\""),
                ("f\"é", "\""),
                ("f\"é\\", "\""),
                ("f\"{x ", "}\""),
                ("f\"{x:.2 /* é", " */}\""),
            ] {
                let text = format!("{prefix}{ch}{suffix}");
                let lexed = lex(&text, ParseLimits::default());
                let start = prefix.len() as u32;
                assert_eq!(
                    lexed.diagnostics.len(),
                    1,
                    "{text:?}: {:?}",
                    lexed.diagnostics
                );
                assert_eq!(lexed.diagnostics[0].code, code, "{text:?}");
                assert_eq!(
                    lexed.diagnostics[0].range,
                    TextRange::new(start, start + ch.len_utf8() as u32)
                );
            }
        }
    }

    #[test]
    fn format_precision_follows_the_complete_interpolation_expression() {
        let text = r###"f"{{{ok ? pick::<List<List<Int?>>>([{a: "}"}], r#"["#, f"{x:.0}") : row?.value ?? 0:.18}}}""###;
        let lexed = lex(text, ParseLimits::default());
        assert!(lexed.diagnostics.is_empty(), "{:?}", lexed.diagnostics);
        let segments: Vec<_> = significant_tokens(text, &lexed)
            .into_iter()
            .filter(|(kind, _)| matches!(kind, K::FmtColon | K::FmtPrecision | K::FmtEscape))
            .collect();
        assert_eq!(
            segments,
            [
                (K::FmtEscape, "{{"),
                (K::FmtColon, ":"),
                (K::FmtPrecision, ".0"),
                (K::FmtColon, ":"),
                (K::FmtPrecision, ".18"),
                (K::FmtEscape, "}}"),
            ]
        );
        let lexed = lex_interpolation(
            "{ok ? scale::<List<Int?>>(x) : y:.19}",
            ParseLimits::default(),
        );
        assert_eq!(lexed.diagnostics[0].code, D::InvalidPrecision);
        assert!(
            lexed
                .tokens
                .iter()
                .any(|token| token.kind == K::FmtPrecision)
        );
    }

    #[test]
    fn interpolation_delimiters_count_toward_the_lexer_depth_limit() {
        let text = r#"f"{([x])}""#;
        let limits = ParseLimits {
            max_depth: 3,
            ..ParseLimits::default()
        };
        let lexed = lex(text, limits);
        assert_eq!(lexed.diagnostics[0].code, D::DepthLimitExceeded);
        assert_eq!(lexed.truncation, Some(4));
        assert_eq!(
            significant_tokens(text, &lexed),
            [
                (K::FmtOpen, "f\""),
                (K::InterpOpen, "{"),
                (K::LParen, "("),
                (K::ErrorToken, "[x])}\""),
            ]
        );
    }
}
