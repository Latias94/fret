use crate::lexer::forbidden_control;

pub(crate) fn split_raw_open(text: &str) -> Option<(&str, &str)> {
    let text = text.strip_prefix('r')?;
    let hashes = text.bytes().take_while(|&byte| byte == b'#').count();
    let (marks, rest) = text.split_at(hashes);
    Some((marks, rest.strip_prefix('"')?))
}

pub(crate) fn raw_closing_quote(body: &str, marks: &str) -> Option<usize> {
    body.match_indices('"')
        .find_map(|(quote, _)| body[quote + 1..].starts_with(marks).then_some(quote))
}

/// Decodes a complete cooked or raw Fret string literal.
/// Returns `None` for malformed delimiters, escapes, or Unicode scalars.
pub fn decode_string_literal(text: &str) -> Option<String> {
    if text.starts_with('r') {
        let (marks, body) = split_raw_open(text)?;
        let quote = raw_closing_quote(body, marks)?;
        if quote + 1 + marks.len() != body.len() {
            return None;
        }
        let body = &body[..quote];
        let valid = body.char_indices().all(|(offset, ch)| {
            forbidden_control(ch).is_none()
                || ch == '\r' && body.as_bytes().get(offset + 1) == Some(&b'\n')
        });
        return valid.then(|| body.to_owned());
    }
    decode_cooked_string_body(text.strip_prefix('"')?.strip_suffix('"')?)
}

/// Decodes the content of a cooked string, including escapes in format strings.
pub fn decode_cooked_string_body(mut source: &str) -> Option<String> {
    let mut decoded = String::with_capacity(source.len());
    while !source.is_empty() {
        let mut chars = source.chars();
        let ch = chars.next()?;
        source = chars.as_str();
        decoded.push(match ch {
            '"' | '\r' | '\n' => return None,
            '\\' => {
                let mut escape = source.chars();
                let ch = escape.next()?;
                source = escape.as_str();
                match ch {
                    '"' | '\\' => ch,
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'u' => {
                        let (scalar, rest) = source.strip_prefix('{')?.split_once('}')?;
                        if !(1..=6).contains(&scalar.len())
                            || !scalar.bytes().all(|b| b.is_ascii_hexdigit())
                        {
                            return None;
                        }
                        source = rest;
                        char::from_u32(u32::from_str_radix(scalar, 16).ok()?)?
                    }
                    _ => return None,
                }
            }
            _ if forbidden_control(ch).is_some() => return None,
            _ => ch,
        });
    }
    Some(decoded)
}

#[cfg(test)]
mod tests {
    use super::decode_string_literal;

    #[test]
    fn cooked_and_raw_literals() {
        assert_eq!(
            decode_string_literal(r#""a\n\r\t\\\"\u{1F600}""#).as_deref(),
            Some("a\n\r\t\\\"😀")
        );
        assert_eq!(
            decode_string_literal(r###"r##"a\n"#b"##"###).as_deref(),
            Some(r##"a\n"#b"##)
        );
        assert_eq!(decode_string_literal("r\"\" "), None);
        assert_eq!(decode_string_literal("r\"\"").as_deref(), Some(""));
        assert_eq!(decode_string_literal("\"a\t\"").as_deref(), Some("a\t"));
        assert_eq!(
            decode_string_literal(r#""\u{202e}""#).as_deref(),
            Some("\u{202e}")
        );
    }

    #[test]
    fn raw_strings_share_the_first_matching_closer_with_the_lexer() {
        let marks = "#".repeat(24);
        let body = "a\"###\r\n\t/* body */";
        let raw = format!("r{marks}\"{body}\"{marks}");
        let lexed = crate::lexer::lex(&raw, crate::ParseLimits::default());
        assert!(lexed.diagnostics.is_empty());
        assert_eq!(lexed.tokens[0].kind, crate::SyntaxKind::Raw);
        assert_eq!(lexed.tokens[0].range.len() as usize, raw.len());
        assert_eq!(decode_string_literal(&raw).as_deref(), Some(body));
        assert!(decode_string_literal(&format!("{raw}tail\"{marks}")).is_none());
    }

    #[test]
    fn malformed_literals() {
        for text in [
            r#""\u{123""#,
            r#""\u{}""#,
            r#""\u{0000001}""#,
            r#""\u{D800}""#,
            r#""\u{110000}""#,
            r#""\u{+1}""#,
            r#""\q""#,
            r#""a"b""#,
            r##"r#"a""##,
            "\"a\nb\"",
            "r\"a\r\"",
            "r\"\0\"",
            "\"\\\"",
        ] {
            assert_eq!(decode_string_literal(text), None, "{text:?}");
        }
    }
}
