/// Decodes a complete cooked or raw Fret string literal.
/// Returns `None` for malformed delimiters, escapes, or Unicode scalars.
pub fn decode_string_literal(text: &str) -> Option<String> {
    if let Some(raw) = text.strip_prefix('r') {
        let (marks, inner) = raw.split_once('"')?;
        if marks.len() > 16 || !marks.bytes().all(|byte| byte == b'#') {
            return None;
        }
        let close = format!("\"{marks}");
        let inner = inner.strip_suffix(&close)?;
        let valid = inner.char_indices().all(|(offset, ch)| {
            matches!(ch, '\n' | '\t')
                || ch == '\r' && inner.as_bytes().get(offset + 1) == Some(&b'\n')
                || crate::lexer::forbidden_control(ch).is_none()
        });
        return (valid && !inner.contains(&close)).then(|| inner.to_owned());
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
            _ if crate::lexer::forbidden_control(ch).is_some() => return None,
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
            "\"a\t\"",
            "r\"a\r\"",
            "r\"\0\"",
            "\"\\\"",
        ] {
            assert_eq!(decode_string_literal(text), None, "{text:?}");
        }
    }
}
