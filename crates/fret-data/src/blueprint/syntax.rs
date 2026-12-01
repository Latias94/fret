use std::{borrow::Cow, ops::Range};

use smallvec::SmallVec;

const MAX_PARSE_DEPTH: usize = 128;

#[derive(Debug)]
pub(super) struct RawNode<'a> {
    pub(super) name: Cow<'a, str>,
    pub(super) entries: SmallVec<[RawEntry<'a>; 4]>,
    pub(super) children: Option<Vec<Self>>,
    pub(super) span: Range<usize>,
}

#[derive(Debug)]
pub(super) struct RawEntry<'a> {
    pub(super) name: Option<Cow<'a, str>>,
    pub(super) annotation: Option<Cow<'a, str>>,
    pub(super) value: RawValue<'a>,
    pub(super) span: Range<usize>,
}

#[derive(Debug, PartialEq)]
pub(super) struct RawValue<'a> {
    pub(super) kind: RawKind<'a>,
    pub(super) quoted: bool,
}

#[derive(Debug, PartialEq)]
pub(super) enum RawKind<'a> {
    String(Cow<'a, str>),
    Integer(i128),
    Float(f64),
    Bool(bool),
    Null,
}

#[derive(Debug)]
pub(super) struct SyntaxError {
    pub(super) span: Range<usize>,
    pub(super) message: String,
}

pub(super) fn parse(source: &str) -> (Vec<RawNode<'_>>, Vec<SyntaxError>) {
    let mut lexer = Lexer {
        source,
        pos: source.len() - source.strip_prefix('\u{feff}').unwrap_or(source).len(),
        errors: Vec::new(),
    };
    let current = lexer.next();
    let mut parser = Parser {
        lexer,
        current,
        end: 0,
    };
    let nodes = parser.nodes(0, true);
    let mut errors = parser.lexer.errors;
    errors.sort_unstable_by_key(|error| (error.span.start, error.span.end));
    (nodes, errors)
}

#[derive(PartialEq)]
enum TokenKind<'a> {
    Value(RawValue<'a>),
    Punct(char),
    Slashdash,
    LineEnd,
    Invalid,
    Eof,
}

struct Token<'a> {
    kind: TokenKind<'a>,
    span: Range<usize>,
    separated: bool,
}

struct Parser<'a> {
    lexer: Lexer<'a>,
    current: Token<'a>,
    end: usize,
}

impl<'a> Parser<'a> {
    fn advance(&mut self) -> Token<'a> {
        let token = std::mem::replace(&mut self.current, self.lexer.next());
        self.end = token.span.end;
        token
    }

    fn error(&mut self, message: &str) {
        self.lexer.error(self.current.span.clone(), message);
    }

    fn unexpected<T>(&mut self, message: &str) -> Result<T, ()> {
        if self.current.kind != TokenKind::Invalid {
            self.error(message);
        }
        Err(())
    }

    fn consume(&mut self, kind: TokenKind<'_>) -> bool {
        if self.current.kind != kind {
            return false;
        }
        self.advance();
        true
    }

    fn slashdash(&mut self) -> bool {
        let discard = self.consume(TokenKind::Slashdash);
        if discard {
            while self.consume(TokenKind::LineEnd) {}
        }
        discard
    }

    fn nodes(&mut self, depth: usize, keep: bool) -> Vec<RawNode<'a>> {
        let mut nodes = Vec::new();
        loop {
            match self.current.kind {
                TokenKind::LineEnd => {
                    self.advance();
                    continue;
                }
                TokenKind::Punct('}') => {
                    if depth == 0 {
                        self.error("unexpected `}`");
                    }
                    self.advance();
                    if depth != 0 {
                        break;
                    }
                    continue;
                }
                TokenKind::Eof => {
                    if depth != 0
                        && self
                            .lexer
                            .errors
                            .last()
                            .is_none_or(|error| error.span != self.current.span)
                    {
                        self.error("expected `}` before end of input");
                    }
                    break;
                }
                _ => {}
            }
            let keep_node = !self.slashdash() && keep;
            match self.node(depth, keep_node) {
                Ok(node) => {
                    if keep_node {
                        nodes.push(node);
                    }
                    if matches!(
                        self.current.kind,
                        TokenKind::LineEnd | TokenKind::Punct(';')
                    ) {
                        self.advance();
                    }
                }
                Err(()) => self.recover_node(),
            }
        }
        nodes
    }

    fn node(&mut self, depth: usize, keep: bool) -> Result<RawNode<'a>, ()> {
        let start = self.current.span.start;
        self.annotation()?;
        let name = self.string("expected a node name")?;
        let mut entries = SmallVec::new();
        let mut children = None;
        let mut saw_block = false;
        while !matches!(
            self.current.kind,
            TokenKind::LineEnd | TokenKind::Punct(';' | '}') | TokenKind::Eof
        ) {
            let discard = self.slashdash();
            if self.current.kind == TokenKind::Punct('{') {
                if !discard && children.is_some() {
                    return self.unexpected("a node can only have one child block");
                }
                saw_block = true;
                let open = self.advance().span;
                let nested = if depth < MAX_PARSE_DEPTH {
                    self.nodes(depth + 1, keep && !discard)
                } else {
                    self.lexer.error(open, "maximum KDL nesting depth exceeded");
                    self.skip_block();
                    Vec::new()
                };
                if !discard {
                    children = Some(nested);
                }
            } else {
                if saw_block {
                    return self.unexpected("only child blocks may follow a child block");
                }
                if !discard && !self.current.separated {
                    return self.unexpected("expected whitespace before the entry");
                }
                if matches!(name.as_ref(), "param" | "state")
                    && entries.is_empty()
                    && let TokenKind::Value(RawValue {
                        kind: RawKind::String(text),
                        ..
                    }) = &self.current.kind
                    && let Some(decl) = text.strip_suffix(':')
                    && !decl.is_empty()
                {
                    let declared = Cow::Owned(decl.to_owned());
                    let span = self.advance().span;
                    let kind = self.string("expected a declaration type")?;
                    let type_span = span.end..self.end;
                    let value = if self.consume(TokenKind::Punct('=')) {
                        let value = self.entry()?;
                        if value.name.is_some() {
                            return self.unexpected("expected a declaration default value");
                        }
                        Some(value)
                    } else if name == "param"
                        && matches!(
                            self.current.kind,
                            TokenKind::LineEnd | TokenKind::Punct(';' | '}') | TokenKind::Eof
                        )
                    {
                        None
                    } else {
                        return self.unexpected("expected `=` after the declaration type");
                    };
                    if keep && !discard {
                        entries.extend([
                            RawEntry {
                                name: None,
                                annotation: None,
                                value: RawValue {
                                    kind: RawKind::String(declared),
                                    quoted: false,
                                },
                                span,
                            },
                            RawEntry {
                                name: Some(Cow::Borrowed("type")),
                                annotation: None,
                                value: RawValue {
                                    kind: RawKind::String(kind),
                                    quoted: false,
                                },
                                span: type_span,
                            },
                        ]);
                        entries.extend(value);
                    }
                } else {
                    let entry = self.entry()?;
                    if keep && !discard {
                        entries.push(entry);
                    }
                }
            }
        }
        Ok(RawNode {
            name,
            entries,
            children,
            span: start..self.end,
        })
    }

    fn entry(&mut self) -> Result<RawEntry<'a>, ()> {
        let start = self.current.span.start;
        let annotation = self.annotation()?;
        let value = self.value("expected an argument or property")?;
        let (name, annotation, value) = match value {
            RawValue {
                kind: RawKind::String(name),
                ..
            } if annotation.is_none() && self.consume(TokenKind::Punct('=')) => (
                Some(name),
                self.annotation()?,
                self.value("expected a property value")?,
            ),
            value => (None, annotation, value),
        };
        Ok(RawEntry {
            name,
            annotation,
            value,
            span: start..self.end,
        })
    }

    fn annotation(&mut self) -> Result<Option<Cow<'a, str>>, ()> {
        if !self.consume(TokenKind::Punct('(')) {
            return Ok(None);
        }
        let name = self.string("expected an annotation name")?;
        if !self.consume(TokenKind::Punct(')')) {
            return self.unexpected("expected `)` after the annotation name");
        }
        Ok(Some(name))
    }

    fn string(&mut self, expected: &str) -> Result<Cow<'a, str>, ()> {
        let span = self.current.span.clone();
        if let RawKind::String(text) = self.value(expected)?.kind {
            Ok(text)
        } else {
            self.lexer.error(span, expected);
            Err(())
        }
    }

    fn value(&mut self, expected: &str) -> Result<RawValue<'a>, ()> {
        if matches!(self.current.kind, TokenKind::Value(_))
            && let TokenKind::Value(value) = self.advance().kind
        {
            return Ok(value);
        }
        self.unexpected(expected)
    }

    fn recover_node(&mut self) {
        loop {
            match self.current.kind {
                TokenKind::Punct('}') | TokenKind::Eof => return,
                TokenKind::LineEnd | TokenKind::Punct(';') => {
                    self.advance();
                    return;
                }
                TokenKind::Punct('{') => {
                    self.advance();
                    self.skip_block();
                }
                _ => {
                    self.advance();
                }
            }
        }
    }

    fn skip_block(&mut self) {
        let mut depth = 1_usize;
        while self.current.kind != TokenKind::Eof {
            match self.advance().kind {
                TokenKind::Punct('{') => depth += 1,
                TokenKind::Punct('}') => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
        }
    }
}

struct Lexer<'a> {
    source: &'a str,
    pos: usize,
    errors: Vec<SyntaxError>,
}

impl<'a> Lexer<'a> {
    fn rest(&self) -> &'a str {
        &self.source[self.pos..]
    }

    fn consume(&mut self, prefix: &str) -> bool {
        if !self.rest().starts_with(prefix) {
            return false;
        }
        self.pos += prefix.len();
        true
    }

    fn take_while(&mut self, keep: impl Fn(char) -> bool) -> &'a str {
        let rest = self.rest();
        let len = rest.find(|ch| !keep(ch)).unwrap_or(rest.len());
        self.pos += len;
        &rest[..len]
    }

    fn newline(&mut self) -> bool {
        let len = newline_len(self.rest());
        self.pos += len;
        len != 0
    }

    fn error(&mut self, span: Range<usize>, message: &str) {
        self.errors.push(SyntaxError {
            span,
            message: message.into(),
        });
    }

    fn next(&mut self) -> Token<'a> {
        let before_gap = self.pos;
        if let Err(start) = self.gap() {
            let span = start..self.pos;
            self.error(
                span.clone(),
                "expected a newline after the line continuation",
            );
            return Token {
                kind: TokenKind::Invalid,
                span,
                separated: start != before_gap,
            };
        }
        let start = self.pos;
        let kind = if self.newline() {
            TokenKind::LineEnd
        } else if self.consume("//") {
            self.line_comment();
            TokenKind::LineEnd
        } else if self.consume("/-") {
            TokenKind::Slashdash
        } else {
            match self.rest().chars().next() {
                None => TokenKind::Eof,
                Some(ch @ ('(' | ')' | '{' | '}' | '=' | ';')) => {
                    self.pos += 1;
                    TokenKind::Punct(ch)
                }
                Some('/' | '[' | ']') => {
                    self.pos += 1;
                    self.error(start..self.pos, "unexpected punctuation");
                    TokenKind::Invalid
                }
                Some(_) => {
                    let hashes = self.take_while(|ch| ch == '#');
                    let quoted = self.rest().starts_with('"');
                    let value = if quoted {
                        self.quoted(hashes).map(RawKind::String)
                    } else {
                        self.take_while(|ch| !is_word_boundary(ch));
                        atom(&self.source[start..self.pos])
                    };
                    match value {
                        Ok(kind) => TokenKind::Value(RawValue { kind, quoted }),
                        Err(message) => {
                            self.error(start..self.pos, message);
                            TokenKind::Invalid
                        }
                    }
                }
            }
        };
        Token {
            kind,
            span: start..self.pos,
            separated: start != before_gap,
        }
    }

    fn gap(&mut self) -> Result<(), usize> {
        loop {
            self.inline_space();
            let start = self.pos;
            if !self.consume("\\") {
                return Ok(());
            }
            self.inline_space();
            if self.consume("//") {
                self.line_comment();
            } else if !self.newline() && !self.rest().is_empty() {
                return Err(start);
            }
        }
    }

    fn inline_space(&mut self) {
        loop {
            self.take_while(is_inline_space);
            let start = self.pos;
            if !self.consume("/*") {
                break;
            }
            let mut depth = 1_usize;
            while depth != 0 {
                if self.consume("*/") {
                    depth -= 1;
                } else if self.consume("/*") {
                    depth += 1;
                } else if self.rest().is_empty() {
                    self.error(start..self.pos, "unterminated block comment");
                    break;
                } else {
                    let body = self.take_while(|ch| ch != '*' && ch != '/');
                    self.check_comment(body);
                    if body.is_empty() {
                        self.pos += 1;
                    }
                }
            }
        }
    }

    fn line_comment(&mut self) {
        let body = self.take_while(|ch| !is_newline(ch));
        self.check_comment(body);
        self.newline();
    }

    fn check_comment(&mut self, body: &str) {
        if let Some((offset, ch)) = body.char_indices().find(|&(_, ch)| is_disallowed(ch)) {
            let start = self.pos - body.len() + offset;
            self.error(
                start..start + ch.len_utf8(),
                "disallowed literal code point in comment",
            );
        }
    }

    fn quoted(&mut self, hashes: &str) -> Result<Cow<'a, str>, &'static str> {
        let quotes = if self.consume("\"\"\"") {
            "\"\"\""
        } else {
            self.pos += 1;
            "\""
        };
        let multiline = quotes.len() == 3;
        let missing_open_newline = multiline && !self.newline();
        let start = self.pos;
        let mut literal_start = start;
        let mut stripped = String::new();
        let mut escaped = false;
        let mut invalid = None;
        loop {
            let rest = self.rest();
            if rest
                .strip_prefix(quotes)
                .is_some_and(|tail| tail.starts_with(hashes))
            {
                let end = self.pos;
                self.pos += quotes.len() + hashes.len();
                if missing_open_newline {
                    return Err("expected a newline after the multiline string opening");
                }
                if let Some(message) = invalid {
                    return Err(message);
                }
                let text = if literal_start == start {
                    Cow::Borrowed(&self.source[start..end])
                } else {
                    stripped.push_str(&self.source[literal_start..end]);
                    Cow::Owned(stripped)
                };
                let text = if multiline {
                    match text {
                        Cow::Borrowed(text) => dedent(text)?,
                        Cow::Owned(text) => Cow::Owned(dedent(&text)?.into_owned()),
                    }
                } else {
                    text
                };
                return if escaped {
                    decode_escapes(&text).map(Cow::Owned)
                } else {
                    Ok(text)
                };
            }
            let Some(ch) = rest.chars().next() else {
                return Err("unterminated string");
            };
            if is_newline(ch) && (!multiline || missing_open_newline) {
                return Err(if multiline {
                    "expected a newline after the multiline string opening"
                } else {
                    "unterminated single-line string"
                });
            }
            if is_disallowed(ch) {
                invalid.get_or_insert("disallowed literal code point in string");
            }
            let offset = self.pos;
            self.pos += ch.len_utf8();
            if ch == '\\' && hashes.is_empty() {
                if !self.take_while(char::is_whitespace).is_empty() {
                    stripped.push_str(&self.source[literal_start..offset]);
                    literal_start = self.pos;
                } else {
                    let rest = self.rest();
                    match escape(rest) {
                        Ok((_, tail)) => {
                            escaped = true;
                            self.pos += rest.len() - tail.len();
                        }
                        Err(message) => {
                            invalid.get_or_insert(message);
                            self.pos += rest.chars().next().map_or(0, char::len_utf8);
                        }
                    }
                }
            }
        }
    }
}

fn is_newline(ch: char) -> bool {
    matches!(
        ch,
        '\r' | '\n' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

fn newline_len(text: &str) -> usize {
    if text.starts_with("\r\n") {
        2
    } else {
        text.chars()
            .next()
            .filter(|&ch| is_newline(ch))
            .map_or(0, char::len_utf8)
    }
}

fn is_inline_space(ch: char) -> bool {
    ch.is_whitespace() && !is_newline(ch)
}

fn is_disallowed(ch: char) -> bool {
    matches!(ch, '\0'..='\u{8}' | '\u{e}'..='\u{1f}' | '\u{7f}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

fn is_word_boundary(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '\\' | '/' | '(' | ')' | '{' | '}' | ';' | '[' | ']' | '"' | '#' | '='
        )
}

fn atom(text: &str) -> Result<RawKind<'_>, &'static str> {
    match text {
        "#true" => return Ok(RawKind::Bool(true)),
        "#false" => return Ok(RawKind::Bool(false)),
        "#null" => return Ok(RawKind::Null),
        "#inf" | "#-inf" | "#nan" => return Err("non-finite numeric literals are not supported"),
        "true" | "false" | "null" | "inf" | "-inf" | "nan" => {
            return Err("reserved keyword must be prefixed with `#` or quoted");
        }
        _ => {}
    }
    if text.chars().any(is_disallowed) {
        return Err("disallowed literal code point");
    }
    if text.starts_with('#') {
        return Err("unknown KDL keyword");
    }
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let starts_with_digit = |ch: char| ch.is_ascii_digit();
    if unsigned.starts_with(starts_with_digit) {
        number(text, unsigned)
    } else if unsigned
        .strip_prefix('.')
        .is_some_and(|tail| tail.starts_with(starts_with_digit))
    {
        Err("decimal numbers require a digit before the decimal point")
    } else {
        Ok(RawKind::String(Cow::Borrowed(text)))
    }
}

fn digit_tail(text: &str, radix: u32) -> Result<&str, &'static str> {
    if !text.starts_with(|ch: char| ch.is_digit(radix)) {
        return Err("expected a digit in the numeric literal");
    }
    Ok(text.trim_start_matches(|ch: char| ch == '_' || ch.is_digit(radix)))
}

fn number<'a>(text: &'a str, unsigned: &str) -> Result<RawKind<'a>, &'static str> {
    let (digits, radix) = [("0x", 16), ("0o", 8), ("0b", 2)]
        .into_iter()
        .find_map(|(prefix, radix)| unsigned.strip_prefix(prefix).map(|tail| (tail, radix)))
        .unwrap_or((unsigned, 10));
    let mut tail = digit_tail(digits, radix)?;
    let mut float = false;
    if radix == 10 {
        if let Some(fraction) = tail.strip_prefix('.') {
            tail = digit_tail(fraction, 10)?;
            float = true;
        }
        if let Some(exponent) = tail.strip_prefix(['e', 'E']) {
            tail = digit_tail(exponent.strip_prefix(['+', '-']).unwrap_or(exponent), 10)?;
            float = true;
        }
    }
    if !tail.is_empty() {
        return Err("invalid numeric literal");
    }
    if float {
        let cleaned: SmallVec<[u8; 32]>;
        let input = if text.contains('_') {
            cleaned = text.bytes().filter(|&byte| byte != b'_').collect();
            std::str::from_utf8(&cleaned).map_err(|_| "invalid numeric literal")?
        } else {
            text
        };
        let value = input
            .parse::<f64>()
            .map_err(|_| "invalid numeric literal")?;
        return if value.is_finite() {
            Ok(RawKind::Float(value))
        } else {
            Err("non-finite numeric literals are not supported")
        };
    }
    let negative = text.starts_with('-');
    digits
        .chars()
        .filter(|&ch| ch != '_')
        .try_fold(0_i128, |value, ch| {
            let digit = i128::from(ch.to_digit(radix)?);
            let value = value.checked_mul(i128::from(radix))?;
            if negative {
                value.checked_sub(digit)
            } else {
                value.checked_add(digit)
            }
        })
        .map(RawKind::Integer)
        .ok_or("integer literal is outside the i128 range")
}

fn dedent(text: &str) -> Result<Cow<'_, str>, &'static str> {
    let indent = text.rsplit(is_newline).next().unwrap_or("");
    if !indent.chars().all(is_inline_space) {
        return Err("expected only whitespace before the multiline string closing");
    }
    let end = &text[..text.len() - indent.len()];
    let content = end
        .strip_suffix("\r\n")
        .or_else(|| end.strip_suffix(is_newline))
        .unwrap_or(end);
    let mut rest = content;
    let mut normalized: Option<String> = None;
    loop {
        let at = rest.find(is_newline).unwrap_or(rest.len());
        let (line, after) = rest.split_at(at);
        let trimmed = if line.chars().all(is_inline_space) {
            ""
        } else {
            line.strip_prefix(indent)
                .ok_or("multiline string line does not match the closing indentation")?
        };
        if after.is_empty() && rest.len() == content.len() {
            return Ok(Cow::Borrowed(trimmed));
        }
        if normalized.is_none()
            && (trimmed.len() != line.len() || (!after.is_empty() && !after.starts_with('\n')))
        {
            normalized = Some(content[..content.len() - rest.len()].to_owned());
        }
        if let Some(output) = &mut normalized {
            output.push_str(trimmed);
            if !after.is_empty() {
                output.push('\n');
            }
        }
        if after.is_empty() {
            break;
        }
        rest = &after[newline_len(after)..];
    }
    Ok(normalized.map_or(Cow::Borrowed(content), Cow::Owned))
}

fn decode_escapes(mut text: &str) -> Result<String, &'static str> {
    let mut decoded = String::with_capacity(text.len());
    while let Some((literal, tail)) = text.split_once('\\') {
        let (ch, rest) = escape(tail)?;
        decoded.push_str(literal);
        decoded.push(ch);
        text = rest;
    }
    decoded.push_str(text);
    Ok(decoded)
}

fn escape(text: &str) -> Result<(char, &str), &'static str> {
    let ch = match text.as_bytes().first() {
        Some(b'"') => '"',
        Some(b'\\') => '\\',
        Some(b'b') => '\u{8}',
        Some(b'f') => '\u{c}',
        Some(b'n') => '\n',
        Some(b'r') => '\r',
        Some(b't') => '\t',
        Some(b's') => ' ',
        Some(b'u') => {
            let invalid = "invalid Unicode escape";
            let body = text.strip_prefix("u{").ok_or(invalid)?;
            let digits = body
                .bytes()
                .take(7)
                .take_while(u8::is_ascii_hexdigit)
                .count();
            if !(1..=6).contains(&digits) {
                return Err(invalid);
            }
            let rest = body[digits..].strip_prefix('}').ok_or(invalid)?;
            let ch = u32::from_str_radix(&body[..digits], 16)
                .ok()
                .and_then(char::from_u32)
                .ok_or(invalid)?;
            return Ok((ch, rest));
        }
        _ => return Err("invalid string escape"),
    };
    Ok((ch, &text[1..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid(source: &str) -> Vec<RawNode<'_>> {
        let (nodes, errors) = parse(source);
        assert!(errors.is_empty(), "{source:?}: {errors:?}");
        nodes
    }

    fn names<'a>(nodes: &'a [RawNode<'_>]) -> Vec<&'a str> {
        nodes.iter().map(|node| node.name.as_ref()).collect()
    }

    #[test]
    fn borrows_unescaped_text_and_tracks_byte_spans() {
        let source =
            "\u{feff}(root)画面 bare \"plain\" #\"\\n\"# \"clé\"=( fmt )\"hi\"{}  // tail\r\nfinal";
        let nodes = valid(source);
        assert_eq!(names(&nodes), ["画面", "final"]);
        let root = &nodes[0];
        assert!(matches!(root.name, Cow::Borrowed("画面")));
        assert_eq!(
            &source[root.span.clone()],
            "(root)画面 bare \"plain\" #\"\\n\"# \"clé\"=( fmt )\"hi\"{}"
        );
        assert!(root.children.as_ref().unwrap().is_empty());
        assert!(nodes[1].children.is_none());
        let [bare, quoted, raw, property] = root.entries.as_slice() else {
            panic!("expected four entries");
        };
        for (entry, text, quoted) in [
            (bare, "bare", false),
            (quoted, "plain", true),
            (raw, "\\n", true),
            (property, "hi", true),
        ] {
            assert!(
                matches!(&entry.value.kind, RawKind::String(Cow::Borrowed(value)) if *value == text)
            );
            assert_eq!(entry.value.quoted, quoted);
        }
        assert!(matches!(property.name, Some(Cow::Borrowed("clé"))));
        assert!(matches!(property.annotation, Some(Cow::Borrowed("fmt"))));
        assert_eq!(&source[property.span.clone()], "\"clé\"=( fmt )\"hi\"");
    }

    #[test]
    fn handles_nested_comments_slashdash_and_child_terminators() {
        let source = concat!(
            "/- kdl-version 2\n",
            "/- // discards a node even across a newline\n",
            "(annotation)hidden { other; }\n",
            "root/-gone=(fmt)hidden/* outer /* inner */ tail */first answer /* equals */ = (int)42 answer=43 ",
            "/-\n (fmt)ignored /-{ before; }{ child; final }/-{ after; };last/-{}"
        );
        let nodes = valid(source);
        assert_eq!(names(&nodes), ["root", "last"]);
        let [first, answer, replacement] = nodes[0].entries.as_slice() else {
            panic!("expected three remaining entries");
        };
        assert_eq!(first.value.kind, RawKind::String(Cow::Borrowed("first")));
        assert_eq!(answer.name.as_deref(), Some("answer"));
        assert_eq!(answer.annotation.as_deref(), Some("int"));
        assert_eq!(answer.value.kind, RawKind::Integer(42));
        assert_eq!(replacement.name.as_deref(), Some("answer"));
        assert_eq!(replacement.value.kind, RawKind::Integer(43));
        assert_eq!(
            names(nodes[0].children.as_deref().unwrap()),
            ["child", "final"]
        );
        assert!(nodes[1].children.is_none());
    }

    #[test]
    fn distinguishes_unicode_space_newlines_and_line_continuations() {
        let source = "row\u{a0}1\\/* hidden\nnewline */ // comment\r\n2\u{1680}3\u{85}next\u{b}third\u{c}fourth\u{2028}fifth\u{2029}last\r";
        let nodes = valid(source);
        assert_eq!(
            names(&nodes),
            ["row", "next", "third", "fourth", "fifth", "last"]
        );
        let values = nodes[0]
            .entries
            .iter()
            .map(|entry| &entry.value.kind)
            .collect::<Vec<_>>();
        assert_eq!(
            values,
            [
                &RawKind::Integer(1),
                &RawKind::Integer(2),
                &RawKind::Integer(3)
            ]
        );
    }

    #[test]
    fn decodes_quoted_escapes_without_interpreting_raw_strings() {
        let nodes = valid(concat!(
            r###"node "\"\\\b\f\n\r\t\s\u{1f642}\u{0}" ##"hello "# \n"## #""leading-quote"# "###,
            "\"left\\ \r\n  right\""
        ));
        let expected = [
            "\"\\\u{8}\u{c}\n\r\t 🙂\0",
            "hello \"# \\n",
            "\"leading-quote",
            "leftright",
        ];
        for (entry, expected) in nodes[0].entries.iter().zip(expected) {
            assert_eq!(entry.value.kind, RawKind::String(Cow::Borrowed(expected)));
            assert!(entry.value.quoted);
        }
        assert_eq!(nodes[0].entries.len(), expected.len());
        assert!(matches!(
            &nodes[0].entries[0].value.kind,
            RawKind::String(Cow::Owned(_))
        ));
        assert!(matches!(
            &nodes[0].entries[1].value.kind,
            RawKind::String(Cow::Borrowed(_))
        ));
    }

    #[test]
    fn multiline_strings_dedent_after_removing_whitespace_escapes() {
        let nodes = valid(concat!(
            "node \"\"\"\r\n  start\\r\\n\r\n \t\r\n    deep\u{2028}  end\r  \"\"\"\n",
            "raw ##\"\"\"\n\t\\s\n\t\"\"\"# is text\n\t\"\"\"##\n",
            "borrowed \"\"\"\nfirst\nsecond\n\"\"\"\n",
            "empty #\"\"\"\n  \"\"\"#\n",
            "one \"\"\"\n  just one line\n  \"\"\"\n",
            "continued \"\"\"\n  foo \\\nbar\n  baz\n  \\   \"\"\""
        ));
        let expected = [
            "start\r\n\n\n  deep\nend",
            "\\s\n\"\"\"# is text",
            "first\nsecond",
            "",
            "just one line",
            "foo bar\nbaz",
        ];
        assert_eq!(nodes.len(), expected.len());
        for (node, expected) in nodes.iter().zip(expected) {
            assert_eq!(
                node.entries[0].value.kind,
                RawKind::String(Cow::Borrowed(expected))
            );
        }
        for index in [2, 3, 4] {
            assert!(matches!(
                &nodes[index].entries[0].value.kind,
                RawKind::String(Cow::Borrowed(_))
            ));
        }
    }

    #[test]
    fn parses_numeric_forms_and_preserves_kind() {
        let source = format!(
            "values -0x{:x} {} 0xCA_FE___ +0o775 -0b10__1 07_ 5E2 +0.5__E-1_ -0.0 #true #false #null _12 -. +.tool +inf",
            i128::MIN.unsigned_abs(),
            i128::MAX
        );
        let nodes = valid(&source);
        let expected = [
            RawKind::Integer(i128::MIN),
            RawKind::Integer(i128::MAX),
            RawKind::Integer(0xcafe),
            RawKind::Integer(0o775),
            RawKind::Integer(-5),
            RawKind::Integer(7),
            RawKind::Float(500.0),
            RawKind::Float(0.05),
            RawKind::Float(-0.0),
            RawKind::Bool(true),
            RawKind::Bool(false),
            RawKind::Null,
            RawKind::String(Cow::Borrowed("_12")),
            RawKind::String(Cow::Borrowed("-.")),
            RawKind::String(Cow::Borrowed("+.tool")),
            RawKind::String(Cow::Borrowed("+inf")),
        ];
        assert_eq!(nodes[0].entries.len(), expected.len());
        for (entry, expected) in nodes[0].entries.iter().zip(expected) {
            assert_eq!(entry.value.kind, expected);
            assert!(!entry.value.quoted);
        }
        assert!(
            matches!(nodes[0].entries[8].value.kind, RawKind::Float(value) if value.is_sign_negative())
        );
    }

    #[test]
    fn rejects_malformed_atoms_and_separators() {
        for source in [
            "row true",
            "row -inf",
            "row #True",
            "row 16px",
            "row .1",
            "row -.1",
            "row 1.",
            "row 1e_2",
            "row 0x_1",
            "row 0O1",
            "row 0b102",
            "row 0x+1",
            "row r#\"old\"#",
            "row \"a\"\"b\"",
            "row(typed)1",
            "row 1=foo",
            "row #true=foo",
            "row (type)name=foo",
            "row (42)foo",
            "row field=/- 1",
            "row /- /- drop",
            "row /-",
            "row /- {} extra",
            "row {} {}",
            "row { a;; final }",
            "row { other }next",
            "row []",
            "row \\still-here",
            "row field=\nother",
            "row (type\n)word",
            ";",
            "row { child",
        ] {
            let (_, errors) = parse(source);
            assert!(!errors.is_empty(), "accepted {source:?}");
        }
    }

    #[test]
    fn rejects_non_finite_numbers_and_overflow() {
        for value in ["#inf", "#-inf", "#nan", "1e999", "-1.0E+400"] {
            let source = format!("node {value}");
            let (_, errors) = parse(&source);
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(&source[errors[0].span.clone()], value);
            assert!(errors[0].message.contains("non-finite"));
        }
        for value in [
            "170141183460469231731687303715884105728",
            "-0x80000000000000000000000000000001",
        ] {
            let source = format!("node {value}");
            let (_, errors) = parse(&source);
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(&source[errors[0].span.clone()], value);
            assert!(errors[0].message.contains("i128"));
        }
    }

    #[test]
    fn rejects_invalid_strings_and_disallowed_literal_code_points() {
        for source in [
            "node \"\\q\"",
            "node \"\\u{}\"",
            "node \"\\u{+A}\"",
            "node \"\\u{D800}\"",
            "node \"\\u{110000}\"",
            "node \"\\u{0000001}\"",
            "node \"\\u{1\\ \nF}\"",
            "node \"raw\nnewline\"",
            "node #\"raw\nnewline\"#",
            "node ##\"no matching close\"#",
            "node \"\"\"missing opener newline\"\"\"",
            "node \"\"\"\n  invalid closing line\"\"\"",
            "node \"\"\"\n\tline\n  \"\"\"",
            "node \"\"\"\n  escaped last newline\\\n  \"\"\"",
            "node \u{200f}",
            "node \"\0\"",
            "node #\"\u{7f}\"#",
            "node // forbidden \u{feff}",
            "/* forbidden \u{2069} */",
            "/* unterminated /* inner */",
        ] {
            let (_, errors) = parse(source);
            assert!(!errors.is_empty(), "accepted {source:?}");
        }
    }

    #[test]
    fn recovers_multiple_errors_at_node_boundaries() {
        let source = "node bad=;\nwrapper { broken 9px\n okay; lost \"not closed\n \"still okay\" }\nroot bad=\"a\"\"b\"; after\n}\nfinished";
        let (nodes, errors) = parse(source);
        assert_eq!(names(&nodes), ["wrapper", "after", "finished"]);
        assert_eq!(
            names(nodes[0].children.as_deref().unwrap()),
            ["okay", "still okay"]
        );
        let fragments = errors
            .iter()
            .map(|error| &source[error.span.clone()])
            .collect::<Vec<_>>();
        assert_eq!(fragments, [";", "9px", "\"not closed", "\"b\"", "}"]);
    }

    #[test]
    fn accepts_exact_depth_limit_and_iteratively_skips_deeper_blocks() {
        let source = format!(
            "{}leaf \"literal }} brace\"{}; next",
            "branch{".repeat(MAX_PARSE_DEPTH),
            "}".repeat(MAX_PARSE_DEPTH)
        );
        let nodes = valid(&source);
        let mut node = &nodes[0];
        for _ in 0..MAX_PARSE_DEPTH {
            node = &node.children.as_deref().unwrap()[0];
        }
        assert_eq!(node.name, "leaf");
        assert_eq!(nodes[1].name, "next");

        for opener in ["branch{", "branch/-{"] {
            let depth = MAX_PARSE_DEPTH + 64;
            let source = format!(
                "{}leaf \"literal }} brace\"{}; next",
                opener.repeat(depth),
                "}".repeat(depth)
            );
            let (nodes, errors) = parse(&source);
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert_eq!(
                errors[0].span.start,
                opener.len() * (MAX_PARSE_DEPTH + 1) - 1
            );
            assert!(errors[0].message.contains("nesting depth"));
            assert_eq!(nodes.last().unwrap().name, "next");
        }
        let unclosed = "branch{".repeat(MAX_PARSE_DEPTH);
        let (_, errors) = parse(&unclosed);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0].span, unclosed.len()..unclosed.len());
    }

    #[test]
    fn handles_deep_comments_and_long_raw_delimiters_without_recursing() {
        let count = MAX_PARSE_DEPTH * 4;
        let hashes = "#".repeat(count);
        let source = format!(
            "{}comment{} node {hashes}\"raw\"#delimiter\"{hashes}",
            "/*".repeat(count),
            "*/".repeat(count)
        );
        let nodes = valid(&source);
        assert!(matches!(
            &nodes[0].entries[0].value.kind,
            RawKind::String(Cow::Borrowed("raw\"#delimiter"))
        ));
    }
}
