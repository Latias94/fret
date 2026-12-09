//! Bounded Fluent message parsing and package-local localization signatures.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};

use crate::CompilerDiagnostic;

const MAX_CATALOG_BYTES: usize = 8 * 1024 * 1024;
const MAX_MESSAGE_BYTES: usize = 128 * 1024;
const MAX_DIAGNOSTICS: usize = 32;
const MAX_PARTS: usize = 4096;
const MAX_DEPTH: usize = 16;
const MAX_VARIANTS: usize = 128;

/// The `OP_LOAD_I18N` operand has one reserved value for `input_prompt`.
pub(crate) const MAX_MESSAGE_GROUPS: usize = u16::MAX as usize;

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ParsedMessage {
    pub(crate) pattern: Pattern,
    pub(crate) variables: BTreeSet<String>,
    pub(crate) inline: BTreeSet<String>,
    pub(crate) selectors: BTreeSet<String>,
    pub(crate) span: (u32, u32),
}

impl ParsedMessage {
    /// A locale can introduce a select on an existing text variable, for example for plurals.
    pub(crate) fn same_signature(&self, other: &Self) -> bool {
        self.variables == other.variables && self.inline == other.inline
    }
}

#[derive(Debug)]
pub(crate) struct MessageGroup {
    pub(crate) key: String,
    pub(crate) canonical_locale: String,
    pub(crate) canonical: ParsedMessage,
    pub(crate) translations: BTreeMap<String, ParsedMessage>,
    bound_inline: Option<BTreeSet<String>>,
}

impl MessageGroup {
    pub(crate) fn new(key: String, canonical_locale: String, canonical: ParsedMessage) -> Self {
        Self {
            key,
            canonical_locale,
            canonical,
            translations: BTreeMap::new(),
            bound_inline: None,
        }
    }

    pub(crate) fn matches_arguments(
        &self,
        args: &BTreeSet<String>,
        inline: &BTreeSet<String>,
    ) -> bool {
        let canonical = &self.canonical;
        self.bound_inline
            .as_ref()
            .is_none_or(|bound| bound == inline)
            && args.is_disjoint(inline)
            && canonical.inline.is_subset(inline)
            && args
                .union(inline)
                .eq(canonical.variables.union(&canonical.inline))
            && std::iter::once(canonical)
                .chain(self.translations.values())
                .all(|message| message.selectors.is_subset(args))
    }

    /// Fixes the binding layout for this group. Plain `$name` placeables may bind either record.
    pub(crate) fn bind_arguments(
        &mut self,
        args: &BTreeSet<String>,
        inline: &BTreeSet<String>,
    ) -> bool {
        if !self.matches_arguments(args, inline) {
            return false;
        }
        self.bound_inline.get_or_insert_with(|| inline.clone());
        true
    }

    pub(crate) fn inline_names(&self) -> &BTreeSet<String> {
        self.bound_inline.as_ref().unwrap_or(&self.canonical.inline)
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Pattern(Vec<Part>);

impl Pattern {
    pub(crate) fn parts(&self) -> &[Part] {
        &self.0
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Part {
    Text(String),
    Variable(String),
    Inline {
        slot: String,
        fallback: Pattern,
    },
    Select {
        selector: String,
        variants: Vec<Variant>,
        default: u16,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Variant {
    pub(crate) key: VariantKey,
    pub(crate) pattern: Pattern,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum VariantKey {
    Name(String),
    Number(u64),
}

/// Parses messages, preserving UTF-8 byte positions in the original `.ftl` for diagnostics.
/// Message IDs also permit dotted Fret keys such as `hud.hold`.
pub(crate) fn parse_catalog(
    path: &str,
    source: &str,
) -> Result<BTreeMap<String, ParsedMessage>, Vec<CompilerDiagnostic>> {
    if source.len() > MAX_CATALOG_BYTES {
        return Err(vec![CompilerDiagnostic::error(
            "E607",
            path,
            None,
            "Fluent catalog exceeds the 8 MiB source limit",
        )]);
    }
    let mut catalog = CatalogParser {
        path,
        source,
        messages: BTreeMap::new(),
        errors: Vec::new(),
    };
    let text = source.strip_prefix('\u{feff}').unwrap_or(source);
    let mut start = source.len() - text.len();
    let mut active: Option<MessageSource<'_>> = None;
    for raw_line in text.split_inclusive('\n') {
        let line_start = start;
        start += raw_line.len();
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let trimmed = trim_horizontal(line);
        if trimmed.is_empty() {
            continue;
        }
        if active.is_some() && (line.len() != trimmed.len() || trimmed.starts_with('}')) {
            if is_attribute(trimmed) {
                catalog.problem(
                    line_start + line.len() - trimmed.len(),
                    "Fluent message attributes are unsupported",
                );
            }
            continue;
        }
        if let Some(message) = active.take() {
            catalog.finish(message, line_start);
        }
        if catalog.errors.len() >= MAX_DIAGNOSTICS {
            break;
        }
        if line.starts_with('#') {
            continue;
        }
        match line.split_once('=') {
            Some((left, _)) if message_key(left.trim_end()) => {
                active = Some(MessageSource {
                    key: left.trim_end(),
                    key_start: line_start,
                    value_start: line_start + left.len() + 1,
                });
            }
            _ => catalog.problem(line_start, "expected a Fluent message ID followed by `=`"),
        }
    }
    if let Some(message) = active {
        catalog.finish(message, source.len());
    }
    if catalog.errors.is_empty() {
        Ok(catalog.messages)
    } else {
        Err(catalog.errors)
    }
}

struct CatalogParser<'a> {
    path: &'a str,
    source: &'a str,
    messages: BTreeMap<String, ParsedMessage>,
    errors: Vec<CompilerDiagnostic>,
}

struct MessageSource<'a> {
    key: &'a str,
    key_start: usize,
    value_start: usize,
}

impl CatalogParser<'_> {
    fn problem(&mut self, at: usize, message: impl Into<String>) {
        if self.errors.len() >= MAX_DIAGNOSTICS {
            return;
        }
        let char_bytes = self
            .source
            .get(at..)
            .and_then(|rest| rest.chars().next())
            .map_or(0, char::len_utf8);
        let span = byte_span(at, at + char_bytes);
        self.errors.push(CompilerDiagnostic::error(
            "E607",
            self.path,
            Some(span),
            message,
        ));
    }

    fn finish(&mut self, raw: MessageSource<'_>, end: usize) {
        let Some(value) = self.source.get(raw.value_start..end) else {
            return;
        };
        if value.len() > MAX_MESSAGE_BYTES {
            self.problem(
                raw.key_start,
                format!(
                    "Fluent message `{}` exceeds the 128 KiB source limit",
                    raw.key
                ),
            );
            return;
        }
        if self.messages.len() >= MAX_MESSAGE_GROUPS {
            self.problem(raw.key_start, "Fluent catalog has too many message IDs");
            return;
        }
        let located = LocatedText::new(value, raw.value_start);
        let value = located.text.trim_start();
        let start = located.text.len() - value.len();
        let value = value.trim_end();
        let Some(end) = value.len().checked_add(start) else {
            return;
        };
        let mut parser = PatternParser::new(value);
        let parsed = parser.pattern(End::Message, 0).and_then(|pattern| {
            if pattern.parts().is_empty() {
                return parser.error("Fluent message requires a value");
            }
            if !parser.selectors.is_disjoint(&parser.inline) {
                return Err(ParseError {
                    at: 0,
                    message: "a Fluent selector cannot also be an inline slot",
                });
            }
            Ok(ParsedMessage {
                pattern,
                variables: parser.variables,
                inline: parser.inline,
                selectors: parser.selectors,
                span: byte_span(raw.key_start, located.original(end)),
            })
        });
        match parsed {
            Ok(message) => match self.messages.entry(raw.key.to_owned()) {
                Entry::Vacant(entry) => {
                    entry.insert(message);
                }
                Entry::Occupied(_) => self.problem(
                    raw.key_start,
                    format!("duplicate Fluent message ID `{}`", raw.key),
                ),
            },
            Err(err) => self.problem(
                located.original(start + err.at),
                format!("message `{}`: {}", raw.key, err.message),
            ),
        }
    }
}

fn byte_span(start: usize, end: usize) -> (u32, u32) {
    (
        u32::try_from(start).unwrap_or(u32::MAX),
        u32::try_from(end).unwrap_or(u32::MAX),
    )
}

fn trim_horizontal(s: &str) -> &str {
    s.trim_start_matches([' ', '\t'])
}

fn identifier_start(c: u8) -> bool {
    c.is_ascii_alphabetic()
}

fn identifier_tail(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')
}

fn identifier_prefix(s: &str) -> Option<(&str, &str)> {
    if !s.bytes().next().is_some_and(identifier_start) {
        return None;
    }
    let len = s.bytes().take_while(|&c| identifier_tail(c)).count();
    s.split_at_checked(len)
}

fn identifier(s: &str) -> bool {
    identifier_prefix(s).is_some_and(|(_, tail)| tail.is_empty())
}

fn message_key(key: &str) -> bool {
    key.split('.').all(identifier)
}

fn is_attribute(line: &str) -> bool {
    line.strip_prefix('.')
        .and_then(identifier_prefix)
        .is_some_and(|(_, tail)| trim_horizontal(tail).starts_with('='))
}

/// Maps positions after stripping the common continuation indent back to the `.ftl` bytes.
struct LocatedText {
    text: String,
    line_starts: Vec<(usize, usize)>,
    end: usize,
}

impl LocatedText {
    fn new(raw: &str, start: usize) -> Self {
        let mut text = String::new();
        let mut line_starts = Vec::new();
        let indent = raw
            .lines()
            .skip(1)
            .filter_map(|line| {
                let tail = trim_horizontal(line);
                (!tail.is_empty() && tail.len() < line.len()).then_some(line.len() - tail.len())
            })
            .min()
            .unwrap_or(0);
        let mut source_start = start;
        for (index, line) in raw.split_inclusive('\n').enumerate() {
            let line_without_end = line.trim_end_matches(['\r', '\n']);
            let leading = line_without_end.len() - trim_horizontal(line_without_end).len();
            let remove = if index == 0 {
                leading
            } else {
                leading.min(indent)
            };
            let tail = line_without_end.get(remove..).unwrap_or_default();
            line_starts.push((text.len(), source_start + remove));
            text.push_str(tail);
            if line.ends_with('\n') {
                text.push('\n');
            }
            source_start += line.len();
        }
        Self {
            text,
            line_starts,
            end: source_start,
        }
    }

    fn original(&self, offset: usize) -> usize {
        self.line_starts
            .partition_point(|&(local, _)| local <= offset)
            .checked_sub(1)
            .and_then(|index| self.line_starts.get(index))
            .map_or(self.end, |&(local, original)| {
                (original + offset - local).min(self.end)
            })
    }
}

#[derive(Clone, Copy)]
enum End<'a> {
    Message,
    Variant,
    Inline(&'a str),
}

struct ParseError {
    at: usize,
    message: &'static str,
}

struct PatternParser<'a> {
    text: &'a str,
    cursor: usize,
    parts: usize,
    variables: BTreeSet<String>,
    inline: BTreeSet<String>,
    selectors: BTreeSet<String>,
}

impl<'a> PatternParser<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            cursor: 0,
            parts: 0,
            variables: BTreeSet::new(),
            inline: BTreeSet::new(),
            selectors: BTreeSet::new(),
        }
    }

    fn rest(&self) -> &'a str {
        self.text.get(self.cursor..).unwrap_or_default()
    }

    fn eat(&mut self, prefix: &str) -> bool {
        if self.rest().starts_with(prefix) {
            self.cursor += prefix.len();
            true
        } else {
            false
        }
    }

    fn next_char(&mut self) -> Option<char> {
        let c = self.rest().chars().next()?;
        self.cursor += c.len_utf8();
        Some(c)
    }

    fn whitespace(&mut self) {
        self.cursor = self.text.len() - self.rest().trim_start().len();
    }

    fn error<T>(&self, message: &'static str) -> Result<T, ParseError> {
        Err(ParseError {
            at: self.cursor,
            message,
        })
    }

    fn pattern(&mut self, end: End<'_>, depth: usize) -> Result<Pattern, ParseError> {
        if depth > MAX_DEPTH {
            return self.error("Fluent pattern nesting exceeds 16 levels");
        }
        let mut parts = Vec::new();
        let mut start = self.cursor;
        loop {
            let Some(offset) = self.rest().find(['{', '}', '<', '\n']) else {
                self.cursor = self.text.len();
                break;
            };
            self.cursor += offset;
            match self.rest().as_bytes().first() {
                Some(b'{') => {
                    self.text_part(&mut parts, start, false)?;
                    self.cursor += 1;
                    let part = self.placeable(depth)?;
                    self.push(&mut parts, part)?;
                    start = self.cursor;
                }
                Some(b'}') if matches!(end, End::Variant) => break,
                Some(b'}') => return self.error("unexpected `}` in Fluent text"),
                Some(b'\n') if matches!(end, End::Variant) && next_variant(self.rest()) => break,
                Some(b'<') => {
                    if let End::Inline(tag) = end
                        && self.rest().starts_with("</")
                    {
                        if closing_len(self.rest(), tag).is_none() {
                            return self.error("mismatched closing tag for Fluent inline slot");
                        }
                        break;
                    }
                    if let Some(slot) = self.inline_opening()? {
                        self.text_part(&mut parts, start, false)?;
                        self.cursor += slot.len;
                        let fallback = if slot.closed {
                            Pattern::default()
                        } else {
                            let fallback = self.pattern(End::Inline(slot.tag), depth + 1)?;
                            let Some(len) = closing_len(self.rest(), slot.tag) else {
                                return self.error("unclosed Fluent inline slot");
                            };
                            self.cursor += len;
                            fallback
                        };
                        self.inline.insert(slot.name.to_owned());
                        self.push(
                            &mut parts,
                            Part::Inline {
                                slot: slot.name.to_owned(),
                                fallback,
                            },
                        )?;
                        start = self.cursor;
                    } else {
                        self.cursor += 1;
                    }
                }
                _ => self.cursor += 1,
            }
        }
        self.text_part(&mut parts, start, matches!(end, End::Variant))?;
        Ok(Pattern(parts))
    }

    fn text_part(
        &mut self,
        parts: &mut Vec<Part>,
        start: usize,
        trim: bool,
    ) -> Result<(), ParseError> {
        let text = self.text.get(start..self.cursor).unwrap_or_default();
        let text = if trim { text.trim_end() } else { text };
        if !text.is_empty() {
            self.push(parts, Part::Text(text.to_owned()))?;
        }
        Ok(())
    }

    fn push(&mut self, parts: &mut Vec<Part>, part: Part) -> Result<(), ParseError> {
        if self.parts == MAX_PARTS {
            return self.error("Fluent message exceeds 4096 pattern parts");
        }
        self.parts += 1;
        if let (Some(Part::Text(current)), Part::Text(text)) = (parts.last_mut(), &part) {
            current.push_str(text);
        } else {
            parts.push(part);
        }
        Ok(())
    }

    fn placeable(&mut self, depth: usize) -> Result<Part, ParseError> {
        self.whitespace();
        if self.eat("\"") {
            let text = self.string_literal()?;
            self.whitespace();
            return if self.eat("}") {
                Ok(Part::Text(text))
            } else {
                self.error("expected `}` after Fluent string literal")
            };
        }
        if !self.eat("$") {
            return self.error("expected a `$variable` or string literal in Fluent placeable");
        }
        let Some((name, _)) = identifier_prefix(self.rest()) else {
            return self.error("expected a Fluent variable name after `$`");
        };
        self.cursor += name.len();
        self.variables.insert(name.to_owned());
        self.whitespace();
        if self.eat("}") {
            return Ok(Part::Variable(name.to_owned()));
        }
        if !self.eat("->") {
            return self.error("expected `}` or `->` after Fluent variable");
        }
        self.selectors.insert(name.to_owned());
        self.select(name, depth)
    }

    fn select(&mut self, name: &str, depth: usize) -> Result<Part, ParseError> {
        let mut variants = Vec::<Variant>::new();
        let mut default = None;
        self.whitespace();
        while !self.eat("}") {
            if variants.len() == MAX_VARIANTS {
                return self.error("Fluent select exceeds 128 variants");
            }
            let is_default = self.eat("*");
            if !self.eat("[") {
                return self.error("expected a `[key]` or `*[key]` Fluent select variant");
            }
            let Some((raw_key, _)) = self.rest().split_once(']') else {
                return self.error("unclosed key in Fluent select variant");
            };
            let Some(key) = variant_key(raw_key.trim_matches([' ', '\t'])) else {
                return self.error(
                    "Fluent select variant key must be an identifier or finite decimal number",
                );
            };
            if variants.iter().any(|variant| variant.key == key) {
                return self.error("duplicate Fluent select variant key");
            }
            if is_default {
                if default.is_some() {
                    return self.error("Fluent select has more than one default variant");
                }
                default = u16::try_from(variants.len()).ok();
            }
            self.cursor += raw_key.len() + 1;
            let body = self.cursor;
            self.whitespace();
            if variant_marker(self.rest())
                && self
                    .text
                    .get(body..self.cursor)
                    .is_some_and(|gap| gap.contains('\n'))
            {
                return self.error("Fluent select variant requires a value");
            }
            let pattern = self.pattern(End::Variant, depth + 1)?;
            if pattern.parts().is_empty() {
                return self.error("Fluent select variant requires a value");
            }
            variants.push(Variant { key, pattern });
            self.whitespace();
        }
        let Some(default) = default else {
            return self.error("Fluent select requires one default variant");
        };
        Ok(Part::Select {
            selector: name.to_owned(),
            variants,
            default,
        })
    }

    fn string_literal(&mut self) -> Result<String, ParseError> {
        let mut text = String::new();
        while let Some(c) = self.next_char() {
            match c {
                '"' => return Ok(text),
                '\r' | '\n' => break,
                '\\' => match self.next_char() {
                    Some(c @ ('\\' | '"')) => text.push(c),
                    Some(c @ ('u' | 'U')) => {
                        let len = if c == 'u' { 4 } else { 6 };
                        let scalar = self
                            .rest()
                            .get(..len)
                            .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
                            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                            .and_then(char::from_u32);
                        let Some(scalar) = scalar else {
                            return self.error("invalid Unicode escape in Fluent string literal");
                        };
                        self.cursor += len;
                        text.push(scalar);
                    }
                    _ => return self.error("invalid escape in Fluent string literal"),
                },
                _ => text.push(c),
            }
        }
        self.error("unclosed Fluent string literal")
    }

    fn inline_opening(&self) -> Result<Option<InlineOpening<'a>>, ParseError> {
        let rest = self.rest();
        let content = rest.strip_prefix('<').unwrap_or(rest);
        let end = content
            .find(['<', '>', '{', '}', '\n'])
            .unwrap_or(content.len());
        let head = content.get(..end).unwrap_or_default();
        if !identifier_prefix(head).is_some_and(|(_, tail)| tail.contains("data-l10n-name")) {
            return Ok(None);
        }
        if !content.get(end..).is_some_and(|tail| tail.starts_with('>')) {
            return self.error("unclosed opening tag for Fluent inline slot");
        }
        let Some((tag, name, closed)) = inline_tag(head) else {
            return self.error(
                "expected `<tag data-l10n-name=\"slot\">` or a self-closing Fluent inline slot",
            );
        };
        Ok(Some(InlineOpening {
            tag,
            name,
            closed,
            len: end + 2,
        }))
    }
}

fn next_variant(rest: &str) -> bool {
    rest.strip_prefix('\n')
        .map(trim_horizontal)
        .is_some_and(variant_marker)
}

fn variant_marker(s: &str) -> bool {
    s.starts_with('[') || s.starts_with("*[")
}

fn variant_key(raw: &str) -> Option<VariantKey> {
    if identifier(raw) {
        return Some(VariantKey::Name(raw.to_owned()));
    }
    let unsigned = raw.strip_prefix('-').unwrap_or(raw);
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    let valid = unsigned.split_once('.').map_or_else(
        || digits(unsigned),
        |(whole, fraction)| digits(whole) && digits(fraction),
    );
    if !valid {
        return None;
    }
    let number: f64 = raw.parse().ok()?;
    let bits = if number == 0.0 { 0 } else { number.to_bits() };
    number.is_finite().then_some(VariantKey::Number(bits))
}

struct InlineOpening<'a> {
    tag: &'a str,
    name: &'a str,
    len: usize,
    closed: bool,
}

fn inline_tag(head: &str) -> Option<(&str, &str, bool)> {
    let (tag, tail) = identifier_prefix(head)?;
    let attr = trim_horizontal(tail);
    if attr.len() == tail.len() {
        return None;
    }
    let name =
        trim_horizontal(trim_horizontal(attr.strip_prefix("data-l10n-name")?).strip_prefix('=')?);
    let quote = name.chars().next().filter(|&c| matches!(c, '"' | '\''))?;
    let (slot, tail) = name.strip_prefix(quote)?.split_once(quote)?;
    if !identifier(slot) {
        return None;
    }
    match trim_horizontal(tail) {
        "" => Some((tag, slot, false)),
        "/" => Some((tag, slot, true)),
        _ => None,
    }
}

fn closing_len(text: &str, tag: &str) -> Option<usize> {
    let rest = trim_horizontal(text.strip_prefix("</")?.strip_prefix(tag)?).strip_prefix('>')?;
    Some(text.len() - rest.len())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn names(values: &[&str]) -> BTreeSet<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    fn message(source: &str) -> ParsedMessage {
        parse_catalog("en-US.ftl", source)
            .unwrap()
            .into_values()
            .next()
            .unwrap()
    }

    #[test]
    fn parses_dotted_keys_dedents_crlf_and_treats_dollars_in_text_as_literals() {
        let source = "\u{feff}## Input hints\r\nhud.hold = Pay $5\r\n    then hold { $key }.\r\n      Continue.\r\n";
        let catalog = parse_catalog("en-US.ftl", source).unwrap();
        let msg = catalog.get("hud.hold").unwrap();
        assert_eq!(msg.variables, names(&["key"]));
        assert_eq!(msg.inline, names(&[]));
        assert_eq!(msg.selectors, names(&[]));
        assert_eq!(msg.span.0 as usize, source.find("hud.hold").unwrap());
        assert_eq!(
            msg.span.1 as usize,
            source.find("Continue.").unwrap() + "Continue.".len()
        );
        assert_eq!(
            msg.pattern.parts(),
            &[
                Part::Text("Pay $5\nthen hold ".into()),
                Part::Variable("key".into()),
                Part::Text(".\n  Continue.".into()),
            ]
        );
    }

    #[test]
    fn compiles_overlay_slots_and_literal_escapes() {
        let msg = message(
            r#"help = { "\u2192 {" }<kbd data-l10n-name="key">{ $fallback }</kbd><icon data-l10n-name='icon'/>"#,
        );
        assert_eq!(msg.inline, names(&["icon", "key"]));
        assert_eq!(msg.variables, names(&["fallback"]));
        assert_eq!(
            msg.pattern.parts(),
            &[
                Part::Text("→ {".into()),
                Part::Inline {
                    slot: "key".into(),
                    fallback: Pattern(vec![Part::Variable("fallback".into())]),
                },
                Part::Inline {
                    slot: "icon".into(),
                    fallback: Pattern::default()
                },
            ]
        );
    }

    #[test]
    fn nested_selects_keep_number_keys_defaults_and_bracket_text() {
        let msg = message(
            r#"amount = { $quantity ->
    [0] [empty]
    [one] { $form ->
        [short] One
       *[long] One item
    }
   *[other] { $quantity } items
}"#,
        );
        assert_eq!(msg.selectors, names(&["form", "quantity"]));
        let [
            Part::Select {
                selector,
                variants,
                default: 2,
            },
        ] = msg.pattern.parts()
        else {
            panic!("expected quantity select");
        };
        assert_eq!(selector, "quantity");
        let [zero, one, other] = variants.as_slice() else {
            panic!("expected three variants");
        };
        assert_eq!(zero.key, VariantKey::Number(0));
        assert_eq!(zero.pattern.parts(), &[Part::Text("[empty]".into())]);
        assert_eq!(one.key, VariantKey::Name("one".into()));
        assert!(matches!(
            one.pattern.parts(),
            [Part::Select { default: 1, .. }]
        ));
        assert_eq!(
            other.pattern.parts(),
            &[
                Part::Variable("quantity".into()),
                Part::Text(" items".into())
            ]
        );
    }

    #[test]
    fn reports_ftl_byte_spans_and_recovers_to_the_next_message() {
        let source = "bad = 修正 { NUMBER($count) }\nrepeat = once\nrepeat = twice\n";
        let errors = parse_catalog("loc/fr.ftl", source).unwrap_err();
        let [bad, duplicate] = errors.as_slice() else {
            panic!("expected both diagnostics: {errors:?}");
        };
        let offset = source.find("NUMBER").unwrap() as u32;
        assert_eq!(bad.code, "E607");
        assert_eq!(bad.path, "loc/fr.ftl");
        assert_eq!(bad.span, Some((offset, offset + 1)));
        assert!(
            duplicate
                .message
                .contains("duplicate Fluent message ID `repeat`")
        );
    }

    #[test]
    fn rejects_unclosed_slots_bad_selects_and_excessive_nesting() {
        let bad = [
            ("a = <b data-l10n-name=\"slot\">missing close", "unclosed"),
            ("a = { $n ->\n    [one] one\n}", "requires one default"),
            (
                "a = { $n ->\n   *[one] one\n   *[other] other\n}",
                "more than one default",
            ),
            (
                "a = { $n ->\n    [1.0] one\n   *[1] another\n}",
                "duplicate Fluent select",
            ),
            (
                "a = { $n ->\n    [one]\n   *[other] other\n}",
                "requires a value",
            ),
        ];
        for (source, expected) in bad {
            let diags = parse_catalog("en.ftl", source).unwrap_err();
            assert!(
                diags.iter().any(|diag| diag.message.contains(expected)),
                "{diags:?}"
            );
        }
        let nested = format!(
            "a = {}text{}",
            "<b data-l10n-name=\"slot\">".repeat(MAX_DEPTH + 1),
            "</b>".repeat(MAX_DEPTH + 1)
        );
        let errors = parse_catalog("en.ftl", &nested).unwrap_err();
        assert!(
            errors
                .iter()
                .any(|diag| diag.message.contains("nesting exceeds"))
        );
    }

    #[test]
    fn binds_frozen_inline_placeables_and_checks_translated_selectors() {
        let mut group = MessageGroup::new(
            "hud.hold".into(),
            "en-US".into(),
            message("hud.hold = Hold { $key } to charge { $ability }."),
        );
        let translated = message("hud.hold = { $ability }: { $key }");
        assert!(group.canonical.same_signature(&translated));
        group.translations.insert("fr".into(), translated);
        assert!(group.bind_arguments(&names(&["ability"]), &names(&["key"])));
        assert_eq!(group.inline_names(), &names(&["key"]));
        assert!(!group.bind_arguments(&names(&["ability", "key"]), &names(&[])));

        let mut group = MessageGroup::new(
            "amount".into(),
            "en".into(),
            message("amount = { $quantity }"),
        );
        let translated = message("amount = { $quantity ->\n   *[other] { $quantity }\n}");
        assert!(group.canonical.same_signature(&translated));
        group.translations.insert("fr".into(), translated);
        assert!(!group.bind_arguments(&names(&[]), &names(&["quantity"])));
        assert!(group.bind_arguments(&names(&["quantity"]), &names(&[])));
    }
}
