use fret_data::{BlueprintError, parse_blueprint};

#[derive(Debug, thiserror::Error)]
pub enum FormatError {
    #[error(transparent)]
    Invalid(#[from] BlueprintError),
    #[error("formatting changed the parsed document")]
    MeaningChanged,
}

/// Formats Native Fret source while preserving comments and literal bytes.
pub fn format_source(source: &str) -> Result<String, FormatError> {
    let _ = parse_blueprint(source)?;
    crate::native::format_native_source(source).map_err(|_| FormatError::MeaningChanged)
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Token<'a> {
    pub(crate) start: usize,
    pub(crate) text: &'a str,
}

/// Splits only source spelling. The compiler remains responsible for validation.
pub(crate) fn tokens(mut text: &str) -> impl Iterator<Item = Token<'_>> {
    let len = text.len();
    std::iter::from_fn(move || {
        text = text.trim_start_matches(|ch: char| ch.is_whitespace() && !is_newline(ch));
        let first = text.chars().next()?;
        let start = len - text.len();
        let end = match first {
            '/' if text.starts_with("/*") => block_comment(text),
            '/' if text.starts_with("//") => line_end(text),
            '/' if text.starts_with("/-") => 2,
            '\\' => continuation(text),
            '\r' if text.starts_with("\r\n") => 2,
            ch if is_newline(ch) || "(){};=/[]".contains(ch) => ch.len_utf8(),
            _ => {
                let hashes = text.bytes().take_while(|&byte| byte == b'#').count();
                if text[hashes..].starts_with('"') {
                    quoted(text, hashes)
                } else {
                    hashes
                        + text[hashes..]
                            .find(is_boundary)
                            .unwrap_or(text.len() - hashes)
                }
            }
        };
        let (token, rest) = text.split_at(end.max(first.len_utf8()));
        text = rest;
        Some(Token { start, text: token })
    })
}

pub(crate) fn is_newline(ch: char) -> bool {
    matches!(
        ch,
        '\r' | '\n' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

fn is_boundary(ch: char) -> bool {
    ch.is_whitespace() || "\\/(){};[]\"#=".contains(ch)
}

fn line_end(text: &str) -> usize {
    text.find(is_newline).unwrap_or(text.len())
}

fn block_comment(text: &str) -> usize {
    let mut depth = 1;
    let mut end = 2;
    while let Some(at) = text[end..].find(['/', '*']) {
        end += at;
        if text[end..].starts_with("*/") {
            end += 2;
            depth -= 1;
            if depth == 0 {
                return end;
            }
        } else if text[end..].starts_with("/*") {
            depth += 1;
            end += 2;
        } else {
            end += 1;
        }
    }
    text.len()
}

fn continuation(text: &str) -> usize {
    let mut end = 1;
    loop {
        let rest = &text[end..];
        let trimmed = rest.trim_start_matches(|ch: char| ch.is_whitespace() && !is_newline(ch));
        end += rest.len() - trimmed.len();
        if trimmed.starts_with("/*") {
            end += block_comment(trimmed);
        } else {
            if trimmed.starts_with("//") {
                end += line_end(trimmed);
            }
            let newline = &text[end..];
            return end
                + if newline.starts_with("\r\n") {
                    2
                } else {
                    newline
                        .chars()
                        .next()
                        .filter(|&c| is_newline(c))
                        .map_or(0, char::len_utf8)
                };
        }
    }
}

fn quoted(text: &str, hashes: usize) -> usize {
    let quote = if text[hashes..].starts_with("\"\"\"") {
        "\"\"\""
    } else {
        "\""
    };
    let delimiter = if hashes == 0 {
        quote.to_owned()
    } else {
        format!("{quote}{}", &text[..hashes])
    };
    let mut end = hashes + quote.len();
    while let Some(at) = text[end..].find(['"', '\\']) {
        end += at;
        if text[end..].starts_with(&delimiter) {
            return end + delimiter.len();
        }
        if hashes == 0 && text.as_bytes()[end] == b'\\' {
            end += 1;
            end += text[end..].chars().next().map_or(0, char::len_utf8);
        } else {
            end += 1;
        }
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_compact_native_modules_with_comments() {
        let source =
            "// keep\n@fret(1)\ntemplate UI{box{width:12px;/* keep */ text{value:\"Hey\"}}}\n";
        let output = format_source(source).unwrap();
        assert!(output.contains("// keep"));
        assert!(output.contains("/* keep */"));
        assert_eq!(format_source(&output).unwrap(), output);
    }

    #[test]
    fn preserves_raw_string_literals_across_formatting() {
        let source =
            "@fret(1)\ntemplate Main { text { value: r#\"a \\\\ b // /*\"#; color: #000000 } }\n";
        let output = format_source(source).unwrap();
        assert!(output.contains("r#\"a \\\\ b // /*\"#"));
        assert_eq!(format_source(&output).unwrap(), output);
    }
}
