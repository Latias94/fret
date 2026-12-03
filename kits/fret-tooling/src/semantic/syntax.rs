use std::iter::Peekable;

use fret_data::{BlueprintEntry, BlueprintNode, UiBlueprint, parse_blueprint};

use crate::{
    ByteSpan,
    format::{Token, is_newline, tokens},
};

pub(super) fn tag_token<'a>(text: &'a str, node: &BlueprintNode) -> Option<Token<'a>> {
    lexemes(text, node.span.into()).nth(usize::from(node.exported))
}

pub(super) fn entry_tokens<'a>(
    text: &'a str,
    entry: &BlueprintEntry,
) -> impl Iterator<Item = Token<'a>> + use<'a> {
    lexemes(text, entry.span.into())
}

fn lexemes(text: &str, span: ByteSpan) -> impl Iterator<Item = Token<'_>> {
    tokens(text.get(span.start..span.end).unwrap_or_default())
        .filter(|token| !trivia(token.text) && !newline(token.text))
        .map(move |token| Token {
            start: span.start + token.start,
            ..token
        })
}

fn newline(text: &str) -> bool {
    text.starts_with(is_newline)
}

fn trivia(text: &str) -> bool {
    text.starts_with("//") || text.starts_with("/*") || text.starts_with('\\')
}

fn token_end(token: Token<'_>) -> usize {
    token.start + token.text.len()
}

fn contents(token: Token<'_>) -> Token<'_> {
    let hashes = token.text.bytes().take_while(|&b| b == b'#').count();
    let inner = &token.text[hashes..];
    let quotes = if inner.starts_with("\"\"\"") {
        3
    } else if inner.starts_with('"') {
        1
    } else {
        return token;
    };
    let mut body = &inner[quotes..];
    let closing_len = hashes + quotes;
    if body.len() >= closing_len && body.ends_with(&token.text[..hashes]) {
        let end = body.len() - hashes;
        if body[..end].ends_with(&inner[..quotes]) {
            body = &body[..end - quotes];
        }
    }
    Token {
        start: token.start + hashes + quotes,
        text: body,
    }
}

/// Maps a compiler-decoded string back to the authored bytes. The fast path also handles raw strings.
#[derive(Debug)]
pub(super) struct Spelling<'a> {
    raw: Token<'a>,
    offsets: Vec<(usize, usize, usize)>,
}

impl<'a> Spelling<'a> {
    pub(super) fn new(token: Token<'a>, decoded: &str) -> Option<Self> {
        let raw = contents(token);
        let mut offsets = Vec::new();
        if raw.text == decoded {
            return Some(Self { raw, offsets });
        }
        let hashes = token.text.bytes().take_while(|&b| b == b'#').count();
        let multiline = token.text[hashes..].starts_with("\"\"\"");
        let mut rest = raw.text;
        // The parser trims the opening and closing lines and dedents multiline strings.
        if multiline {
            rest = rest
                .strip_prefix("\r\n")
                .or_else(|| rest.strip_prefix(is_newline))?;
        }
        for (byte, expected) in decoded.char_indices() {
            let line_start = byte == 0 || decoded[..byte].ends_with(is_newline);
            if multiline && line_start {
                let indent = raw.text.rsplit(is_newline).next()?;
                rest = rest.strip_prefix(indent).unwrap_or(rest);
            }
            loop {
                let start = raw.text.len() - rest.len();
                let (scalar, tail) = if hashes == 0
                    && let Some(escape) = rest.strip_prefix('\\')
                {
                    if escape.starts_with(char::is_whitespace) {
                        rest = escape.trim_start_matches(char::is_whitespace);
                        continue;
                    }
                    unescape(escape)?
                } else if multiline && rest.starts_with("\r\n") {
                    ('\n', &rest[2..])
                } else {
                    let scalar = rest.chars().next()?;
                    (scalar, &rest[scalar.len_utf8()..])
                };
                if scalar != expected {
                    return None;
                }
                offsets.push((byte, start, raw.text.len() - tail.len()));
                rest = tail;
                break;
            }
        }
        Some(Self { raw, offsets })
    }

    pub(super) fn span(&self, start: usize, end: usize) -> Option<ByteSpan> {
        if self.offsets.is_empty() {
            self.raw.text.get(start..end)?;
            return Some(ByteSpan {
                start: self.raw.start + start,
                end: self.raw.start + end,
            });
        }
        let first = self
            .offsets
            .binary_search_by_key(&start, |entry| entry.0)
            .ok()?;
        let last = self
            .offsets
            .partition_point(|entry| entry.0 < end)
            .checked_sub(1)?;
        Some(ByteSpan {
            start: self.raw.start + self.offsets[first].1,
            end: self.raw.start + self.offsets[last].2,
        })
    }
}

fn unescape(text: &str) -> Option<(char, &str)> {
    let mut chars = text.chars();
    let scalar = match chars.next()? {
        'n' => '\n',
        'r' => '\r',
        't' => '\t',
        's' => ' ',
        'b' => '\u{8}',
        'f' => '\u{c}',
        '"' => '"',
        '\\' => '\\',
        'u' => {
            let (hex, tail) = chars.as_str().strip_prefix('{')?.split_once('}')?;
            return Some((char::from_u32(u32::from_str_radix(hex, 16).ok()?)?, tail));
        }
        _ => return None,
    };
    Some((scalar, chars.as_str()))
}

pub(super) fn slot_literals(code: &str, interpolate: bool) -> impl Iterator<Item = ByteSpan> + '_ {
    let mut rest = code;
    let mut expression = !interpolate;
    std::iter::from_fn(move || {
        while let Some(ch) = rest.chars().next() {
            let start = code.len() - rest.len();
            if !expression {
                if rest.starts_with("{{") || rest.starts_with("}}") {
                    rest = &rest[2..];
                    continue;
                }
                expression = ch == '{';
            } else if matches!(ch, '\'' | '"') {
                rest = &rest[quoted_end(rest)?..];
                continue;
            } else if ch == '}' && interpolate {
                expression = false;
            } else if !code[..start]
                .ends_with(|ch: char| ch.is_alphanumeric() || "_.$".contains(ch))
                && !code[..start].ends_with("::")
                && let Some(call) = rest.strip_prefix("has_slot")
                && let Some(arg) = call.trim_start().strip_prefix('(').map(str::trim_start)
                && let Some(end) = quoted_end(arg)
                && let Some(after) = arg[end..].trim_start().strip_prefix(')')
            {
                rest = after;
                let arg_start = code.len() - arg.len();
                return Some(ByteSpan {
                    start: arg_start + 1,
                    end: arg_start + end - 1,
                });
            }
            rest = &rest[ch.len_utf8()..];
        }
        None
    })
}

fn quoted_end(text: &str) -> Option<usize> {
    let mut chars = text.char_indices();
    let (_, quote @ ('\'' | '"')) = chars.next()? else {
        return None;
    };
    while let Some((byte, ch)) = chars.next() {
        if ch == quote {
            return Some(byte + 1);
        }
        if ch == '\\' {
            chars.next()?;
        }
    }
    None
}

fn skip_omitted<'a>(tokens: &mut Peekable<impl Iterator<Item = Token<'a>>>) -> Option<usize> {
    skip_trivia(tokens, true);
    if tokens.next_if(|token| token.text == "{").is_some() {
        let mut depth = 1;
        for token in tokens {
            match token.text {
                "{" => depth += 1,
                "}" => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(token_end(token));
                    }
                }
                _ => {}
            }
        }
        return None;
    }
    let annotated = tokens.peek().is_some_and(|token| token.text == "(");
    let first = skip_value(tokens)?;
    skip_trivia(tokens, false);
    if !annotated && tokens.next_if(|token| token.text == "=").is_some() {
        skip_value(tokens)
    } else {
        Some(first)
    }
}

fn skip_value<'a>(tokens: &mut Peekable<impl Iterator<Item = Token<'a>>>) -> Option<usize> {
    skip_trivia(tokens, false);
    if tokens.next_if(|token| token.text == "(").is_some() {
        skip_trivia(tokens, false);
        tokens.next_if(|token| !newline(token.text))?;
        skip_trivia(tokens, false);
        tokens.next_if(|token| token.text == ")")?;
        skip_trivia(tokens, false);
    }
    tokens
        .next_if(|token| !matches!(token.text, "}" | "{" | ";" | "/-") && !newline(token.text))
        .map(token_end)
}

fn skip_trivia<'a>(tokens: &mut Peekable<impl Iterator<Item = Token<'a>>>, lines: bool) {
    while tokens
        .next_if(|token| trivia(token.text) || lines && newline(token.text))
        .is_some()
    {}
}

#[derive(Debug, Default)]
pub(super) struct Header<'a> {
    words: Vec<Token<'a>>,
    discarded: bool,
}

impl<'a> Header<'a> {
    fn args(&self) -> &[Token<'a>] {
        self.words.get(self.tag_index() + 1..).unwrap_or_default()
    }

    fn tag_index(&self) -> usize {
        usize::from(
            self.words
                .first()
                .is_some_and(|token| token.text == "export"),
        )
    }

    pub(super) fn tag(&self) -> &'a str {
        self.words
            .get(self.tag_index())
            .map_or("", |&token| contents(token).text)
    }

    pub(super) fn first_argument(&self) -> Option<&'a str> {
        let args = self.args();
        let token = *args.first()?;
        (args.get(1).is_none_or(|next| next.text != "=")).then(|| contents(token).text)
    }

    pub(super) fn start(&self) -> Option<usize> {
        self.words.first().map(|token| token.start)
    }

    pub(super) fn properties(&self) -> impl Iterator<Item = &'a str> + '_ {
        self.args()
            .windows(2)
            .filter(|pair| pair[1].text == "=")
            .map(|pair| contents(pair[0]).text)
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) enum Field<'a> {
    Tag,
    Argument,
    Property,
    Value(&'a str),
}

#[derive(Debug)]
pub(super) struct Cursor<'a> {
    pub(super) header: Header<'a>,
    pub(super) parents: Vec<Header<'a>>,
    pub(super) field: Field<'a>,
    pub(super) word: &'a str,
    pub(super) prefix: &'a str,
    pub(super) span: ByteSpan,
    pub(super) quoted: bool,
    pub(super) hidden: bool,
}

impl<'a> Cursor<'a> {
    pub(super) fn at(text: &'a str, byte: usize) -> Self {
        let mut header = Header::default();
        let mut parents = Vec::new();
        let mut active = Token {
            text: "",
            start: byte,
        };
        let mut hidden = false;
        // Ignore the BOM without changing source offsets.
        let offset = text.len() - text.strip_prefix('\u{feff}').unwrap_or(text).len();
        let mut tokens = tokens(&text[offset..])
            .map(|token| Token {
                start: token.start + offset,
                ..token
            })
            .peekable();
        while let Some(token) = tokens.next() {
            if token.start > byte {
                break;
            }
            if token.text == "/-" {
                if header.words.is_empty() {
                    header.discarded = true;
                    skip_trivia(&mut tokens, true);
                } else if byte
                    <= skip_omitted(&mut tokens)
                        .or_else(|| tokens.peek().map(|token| token.start))
                        .unwrap_or(text.len())
                {
                    hidden = true;
                    break;
                }
                continue;
            }
            let delimiter =
                matches!(token.text, "{" | "}" | ";" | "=" | "(" | ")") || newline(token.text);
            if token_end(token) >= byte && !delimiter {
                active = token;
                hidden = trivia(token.text);
                break;
            }
            if token.start == byte {
                break;
            }
            match token.text {
                "{" => parents.push(std::mem::take(&mut header)),
                "}" => {
                    parents.pop();
                    header = Header::default();
                }
                ";" => header = Header::default(),
                text if newline(text) => header = Header::default(),
                text if trivia(text) => {}
                _ => header.words.push(token),
            }
        }
        let tag = header.tag();
        let args = header.args();
        let value = args
            .iter()
            .rposition(|token| token.text == "=")
            .filter(|&index| match &args[index + 1..] {
                [] => true,
                [open, _, close] => open.text == "(" && close.text == ")",
                _ => false,
            });
        let field = if tag.is_empty() {
            Field::Tag
        } else if let Some(property) = value.and_then(|index| index.checked_sub(1)) {
            Field::Value(contents(args[property]).text)
        } else if args.is_empty()
            && matches!(
                tag,
                "import"
                    | "template"
                    | "use"
                    | "slot"
                    | "style"
                    | "theme"
                    | "state"
                    | "computed"
                    | "extern"
                    | "param"
                    | "set"
            )
        {
            Field::Argument
        } else {
            Field::Property
        };
        let inner = contents(active);
        let prefix_len = byte.saturating_sub(inner.start).min(inner.text.len());
        let prefix = inner.text.get(..prefix_len).unwrap_or_default();
        Self {
            hidden: hidden || header.discarded || parents.iter().any(|parent| parent.discarded),
            header,
            parents,
            field,
            word: inner.text,
            prefix,
            span: ByteSpan {
                start: inner.start,
                end: token_end(inner),
            },
            quoted: inner.start != active.start,
        }
    }
}

/// Recover declarations around incomplete nodes using the real parser. Masked nodes retain their
/// byte offsets, and a recovered document is never used as the basis of an edit to that source.
pub(super) fn parse(text: &str) -> (UiBlueprint, bool) {
    let mut error = match parse_blueprint(text) {
        Ok(blueprint) => return (blueprint, true),
        Err(error) => error,
    };
    let mut repaired = text.to_owned();
    let mut depth = 0_usize;
    for token in tokens(text) {
        match token.text {
            "{" => depth += 1,
            "}" => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    if depth > 0 {
        repaired.push('\n');
        repaired.extend(std::iter::repeat_n('}', depth));
        match parse_blueprint(&repaired) {
            Ok(blueprint) => return (blueprint, false),
            Err(current) => error = current,
        }
    }
    // A parser error can change which subsequent statements it was able to recognize.
    // Limit recovery work on a badly malformed buffer.
    for _ in 0..4 {
        let mut spans: Vec<_> = error
            .diagnostics
            .iter()
            .filter_map(|diagnostic| {
                let byte = diagnostic.span.start.min(repaired.len());
                if !repaired.is_char_boundary(byte) {
                    return None;
                }
                let cursor = Cursor::at(&repaired, byte);
                let start = cursor.header.start().or_else(|| {
                    let token = tokens(&repaired[byte..]).next()?;
                    (!matches!(token.text, "}" | ";") && !newline(token.text))
                        .then_some(byte + token.start)
                })?;
                Some(ByteSpan {
                    start,
                    end: statement_end(&repaired, start),
                })
            })
            .collect();
        spans.sort_by_key(|span| (span.start, std::cmp::Reverse(span.end)));
        let mut covered = 0;
        for span in spans {
            let start = covered.max(span.start);
            if let Some(removed) = repaired.get(start..span.end) {
                let mut blank = String::with_capacity(removed.len());
                for ch in removed.chars() {
                    if is_newline(ch) {
                        blank.push(ch);
                    } else {
                        blank.extend(std::iter::repeat_n(' ', ch.len_utf8()));
                    }
                }
                repaired.replace_range(start..span.end, &blank);
                covered = span.end;
            }
        }
        if covered == 0 {
            break;
        }
        match parse_blueprint(&repaired) {
            Ok(blueprint) => return (blueprint, false),
            Err(current) => error = current,
        }
    }
    (UiBlueprint::default(), false)
}

fn statement_end(text: &str, start: usize) -> usize {
    let mut depth = 0;
    for token in tokens(&text[start..]) {
        match token.text {
            "{" => depth += 1,
            "}" if depth == 0 => return start + token.start,
            "}" => {
                depth -= 1;
                if depth == 0 {
                    return start + token_end(token);
                }
            }
            text if depth == 0 && (text == ";" || newline(text)) => return start + token.start,
            _ => {}
        }
    }
    text.len()
}
