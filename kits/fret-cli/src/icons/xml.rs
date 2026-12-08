use std::collections::BTreeMap;

use super::path::SPACE;

pub(super) type Attributes<'a> = BTreeMap<&'a str, &'a str>;

pub(super) enum Tag<'a> {
    Start {
        name: &'a str,
        attrs: Attributes<'a>,
        empty: bool,
    },
    End(&'a str),
}

/// Reads the XML subset used by inline SVG icons. DTDs and entity references are excluded.
pub(super) struct Xml<'a>(&'a str);

impl<'a> Xml<'a> {
    pub fn new(source: &'a str) -> Result<Self, &'static str> {
        if source
            .chars()
            .any(|ch| (ch < ' ' && !SPACE.contains(&ch)) || matches!(ch, '\u{fffe}' | '\u{ffff}'))
        {
            return Err("invalid character in SVG XML");
        }
        let mut xml = Self(source.strip_prefix('\u{feff}').unwrap_or(source));
        if xml.eat("<?xml") {
            let (attrs, _) = xml.attributes("?>")?;
            if attrs.get("version") != Some(&"1.0")
                || attrs
                    .get("encoding")
                    .is_some_and(|value| !value.eq_ignore_ascii_case("UTF-8"))
                || attrs
                    .get("standalone")
                    .is_some_and(|value| !matches!(*value, "yes" | "no"))
                || attrs
                    .keys()
                    .any(|&name| !matches!(name, "version" | "encoding" | "standalone"))
            {
                return Err("expected a UTF-8 XML 1.0 declaration");
            }
        }
        Ok(xml)
    }

    pub fn next(&mut self) -> Result<Option<Tag<'a>>, &'static str> {
        self.whitespace();
        while self.eat("<!--") {
            let (comment, rest) = self.0.split_once("-->").ok_or("unclosed XML comment")?;
            if comment.contains("--") || comment.ends_with('-') {
                return Err("invalid XML comment");
            }
            self.0 = rest;
            self.whitespace();
        }
        if self.0.is_empty() {
            return Ok(None);
        }
        if !self.eat("<") {
            return Err("expected an SVG element");
        }
        if self.0.starts_with(['!', '?']) {
            return Err("unsupported XML declaration or processing instruction");
        }
        let closing = self.eat("/");
        let name = self.name()?;
        if closing {
            self.whitespace();
            if !self.eat(">") {
                return Err("expected '>' after the closing tag name");
            }
            return Ok(Some(Tag::End(name)));
        }
        let (attrs, empty) = self.attributes(">")?;
        Ok(Some(Tag::Start { name, attrs, empty }))
    }

    fn attributes(&mut self, end: &str) -> Result<(Attributes<'a>, bool), &'static str> {
        let mut attrs = Attributes::new();
        loop {
            let len = self.0.len();
            self.whitespace();
            if self.eat(end) {
                return Ok((attrs, false));
            }
            if end == ">" && self.eat("/>") {
                return Ok((attrs, true));
            }
            if self.0.len() == len {
                return Err("expected whitespace before an SVG attribute or the end of the tag");
            }
            let name = self.name()?;
            self.whitespace();
            if !self.eat("=") {
                return Err("expected '=' after an SVG attribute name");
            }
            self.whitespace();
            let quote = self.0.chars().next().filter(|ch| matches!(ch, '"' | '\''));
            let quote = quote.ok_or("expected a quoted SVG attribute value")?;
            let (value, rest) = self.0[1..]
                .split_once(quote)
                .ok_or("unclosed SVG attribute value")?;
            if value.contains(['<', '&']) {
                return Err("SVG attribute values cannot contain markup or entity references");
            }
            if attrs.insert(name, value).is_some() {
                return Err("duplicate SVG attribute");
            }
            self.0 = rest;
        }
    }

    fn name(&mut self) -> Result<&'a str, &'static str> {
        let first = self.0.as_bytes().first().copied();
        if !first.is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_') {
            return Err("expected an SVG element or attribute name");
        }
        let len = self
            .0
            .bytes()
            .take_while(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b':' | b'.')
            })
            .count();
        let (name, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(name)
    }

    fn whitespace(&mut self) {
        self.0 = self.0.trim_start_matches(SPACE);
    }

    fn eat(&mut self, prefix: &str) -> bool {
        if let Some(rest) = self.0.strip_prefix(prefix) {
            self.0 = rest;
            true
        } else {
            false
        }
    }
}
