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
pub(crate) fn forbidden_control(c: char) -> Option<(D, &'static str)> {
    Some(match c {
        '\u{061c}'
        | '\u{200e}'..='\u{200f}'
        | '\u{202a}'..='\u{202e}'
        | '\u{2066}'..='\u{2069}' => (D::BidiControlCharacter, "unescaped bidi control"),
        '\u{200b}'..='\u{200d}' | '\u{2060}' | '\u{feff}' => {
            (D::ZeroWidthControlCharacter, "unescaped zero-width control")
        }
        '\r' => (D::BareCarriageReturn, "bare carriage return"),
        '\u{0}'..='\u{1f}' | '\u{7f}'..='\u{9f}' => {
            (D::ControlCharacter, "unescaped control character")
        }
        _ => return None,
    })
}
fn run_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'%')
}
fn digit_run(bytes: &[u8], mut i: usize, separators: bool) -> usize {
    while bytes.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
        if separators
            && bytes.get(i) == Some(&b'_')
            && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
        {
            i += 1;
        }
    }
    i
}

fn mantissa_prefix(s: &str, separators: bool) -> usize {
    let b = s.as_bytes();
    let i = digit_run(b, 0, separators);
    if i > 0 && b.get(i) == Some(&b'.') && b.get(i + 1).is_some_and(u8::is_ascii_digit) {
        return digit_run(b, i + 1, separators);
    }
    i
}

/// Byte length of a decimal number prefix, including a complete exponent.
fn number_prefix(s: &str) -> usize {
    let b = s.as_bytes();
    let mut i = mantissa_prefix(s, true);
    if i == 0 {
        return 0;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(b.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        let end = digit_run(b, j, true);
        if end > j {
            i = end;
        }
    }
    i
}

#[derive(Clone, Copy, PartialEq, Eq)]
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
    let uint = !magnitude.contains(['.', 'e', 'E']);
    Some(match suffix {
        "" if uint => NumberKind::Uint,
        "" => NumberKind::Number,
        "px" | "rem" | "vw" | "vh" | "vmin" | "vmax" | "%" | "fr" | "ms" | "s" | "deg" | "rad"
        | "turn" | "x" => NumberKind::Unit,
        "u64" if uint && uint_value(magnitude).is_some() => NumberKind::Unit,
        _ => return None,
    })
}

pub(crate) fn uint_value(text: &str) -> Option<u64> {
    if text.is_empty() || digit_run(text.as_bytes(), 0, true) != text.len() {
        return None;
    }
    text.bytes()
        .filter(|&byte| byte != b'_')
        .try_fold(0u64, |value, byte| {
            value.checked_mul(10)?.checked_add(u64::from(byte - b'0'))
        })
}

pub(crate) fn separated_mantissa_with_exponent_marker(text: &str) -> bool {
    text.strip_suffix(['e', 'E']).is_some_and(|mantissa| {
        mantissa.contains('_') && mantissa_prefix(mantissa, true) == mantissa.len()
    })
}

fn numeric_candidate_len(s: &str) -> usize {
    let mut n = s.bytes().take_while(|&b| run_byte(b)).count();
    if matches!(s.as_bytes().get(n), Some(b'+' | b'-'))
        && matches!(s.as_bytes().get(n - 1), Some(b'e' | b'E'))
        && mantissa_prefix(&s[..n - 1], false) == n - 1
    {
        n += 1;
        n += s[n..].bytes().take_while(|&b| run_byte(b)).count();
    }
    n
}

// A key reader may consume part of a raw numeric candidate. Only the ASCII
// characters admitted to that candidate can remain in its unused suffix.
pub(crate) fn lex_candidate_tail(mut tail: &str, mut start: u32) -> Vec<LexToken> {
    let mut tokens = Vec::new();
    while let Some(&first) = tail.as_bytes().first() {
        let (kind, width) = if first.is_ascii_digit() {
            (K::NumCandidate, numeric_candidate_len(tail))
        } else if first.is_ascii_alphabetic() || first == b'_' {
            (
                K::Ident,
                tail.bytes()
                    .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                    .count(),
            )
        } else {
            PUNCT
                .iter()
                .find_map(|(spelling, kind)| {
                    tail.starts_with(spelling)
                        .then_some((*kind, spelling.len()))
                })
                .unwrap_or((K::ErrorToken, 1))
        };
        let end = start + width as u32;
        tokens.push(LexToken {
            kind,
            range: TextRange::new(start, end),
        });
        start = end;
        tail = &tail[width..];
    }
    tokens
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
    fn check_controls(&mut self, start: usize, end: usize, multiline: bool) {
        for (offset, ch) in self.source[start..end].char_indices() {
            let position = start + offset;
            if multiline
                && (matches!(ch, '\t' | '\n')
                    || (ch == '\r' && self.source.as_bytes().get(position + 1) == Some(&b'\n')))
            {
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
            self.check_controls(start, end, true);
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
        if b == b'r' {
            let hashes = s.as_bytes()[1..].iter().take_while(|&&b| b == b'#').count();
            if s.as_bytes().get(hashes + 1) == Some(&b'"') {
                let open = hashes + 2;
                let close = format!("\"{}", "#".repeat(hashes));
                let valid = hashes <= 16;
                let closing = s[open..].find(&close);
                if !valid {
                    self.error(
                        D::UnexpectedToken,
                        start,
                        start + open,
                        "raw delimiter exceeds sixteen hashes",
                    );
                }
                if let Some(i) = closing {
                    let end = start + open + i + close.len();
                    self.check_controls(start + open, end, true);
                    return self.emit(if valid { K::Raw } else { K::ErrorToken }, end);
                }
                self.check_controls(start + open, self.source.len(), true);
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
                    '"' => {
                        self.check_controls(start, i + 1, false);
                        return self.emit(K::String, i + 1);
                    }
                    '\r' | '\n' => break,
                    '\\' => i = self.escape(i),
                    _ => i += c.len_utf8(),
                }
            }
            self.check_controls(start, i, false);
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
            return self.emit(K::NumCandidate, start + numeric_candidate_len(s));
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
        let (code, message) =
            forbidden_control(c).unwrap_or((D::UnexpectedToken, "unexpected character"));
        self.error(code, start, start + c.len_utf8(), message);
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
                    self.check_controls(start, end, false);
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
                _ if forbidden_control(c).is_some() => {
                    self.check_controls(start, start + c.len_utf8(), false);
                    self.emit(K::ErrorToken, start + c.len_utf8());
                }
                _ => {
                    let n = s
                        .char_indices()
                        .find(|&(_, c)| {
                            matches!(c, '"' | '{' | '}' | '\\') || forbidden_control(c).is_some()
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
                && !s.starts_with("::")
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
        while self.trivia().is_some() {}
        if self.truncation.is_some() {
            return;
        }
        let start = self.pos;
        let width = self.tail().strip_prefix('.').map_or(0, |digits| {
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
        if width != 0 {
            self.emit(K::FmtPrecision, end);
        }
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
    ("...", K::Ellipsis),
    ("$(", K::QueryOpen),
    ("??", K::Coalesce),
    ("||", K::Or),
    ("|", K::Pipe),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_candidates_are_classified_only_by_value_readers() {
        for (text, expected) in [
            ("0", Some(NumberKind::Uint)),
            ("0001", Some(NumberKind::Uint)),
            ("99999999999999999999999", Some(NumberKind::Uint)),
            ("1.2", Some(NumberKind::Number)),
            ("1E+2", Some(NumberKind::Number)),
            ("1e-2px", Some(NumberKind::Unit)),
            ("50%", Some(NumberKind::Unit)),
            ("18446744073709551615u64", Some(NumberKind::Unit)),
            ("1_000_000", Some(NumberKind::Uint)),
            ("16_384px", Some(NumberKind::Unit)),
            ("18_446_744_073_709_551_615u64", Some(NumberKind::Unit)),
            ("0.000_5", Some(NumberKind::Number)),
            ("1e1_0", Some(NumberKind::Number)),
            ("50%2", None),
            ("2.foo", None),
            ("2xs", None),
            ("1e-", None),
            ("1.0u64", None),
            ("18446744073709551616u64", None),
            ("18_446_744_073_709_551_616u64", None),
            ("100_px", None),
            ("1_.0", None),
            ("1._0", None),
            ("1e_2", None),
            ("1e+_2", None),
            ("1__0", None),
            ("1_", None),
        ] {
            let lexed = lex(text, ParseLimits::default());
            assert!(lexed.diagnostics.is_empty(), "{text}");
            assert_eq!(lexed.tokens[0].kind, K::NumCandidate);
            assert_eq!(lexed.tokens[0].range, TextRange::new(0, text.len() as u32));
            assert!(number_kind(text) == expected, "{text}");
        }
    }

    #[test]
    fn separated_mantissa_does_not_change_frozen_exponent_tokenization() {
        let text = "1_0.2_5e-1_0px";
        let lexed = lex(text, ParseLimits::default());
        let tokens: Vec<_> = lexed
            .tokens
            .iter()
            .map(|token| {
                (
                    token.kind,
                    &text[token.range.start as usize..token.range.end as usize],
                )
            })
            .collect();
        assert_eq!(
            tokens,
            [
                (K::NumCandidate, "1_0.2_5e"),
                (K::Minus, "-"),
                (K::NumCandidate, "1_0px"),
                (K::Eof, "")
            ]
        );
        assert!(number_kind(text) == Some(NumberKind::Unit));
    }
}
